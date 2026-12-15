#!/usr/bin/env node
// 防线 5：Headless (Docker/Server) 端到端一键回归脚本。
//
// 用法：
//   node scripts/verify-docker-e2e.mjs [--skip-build]
//
// 完全隔离在 %TEMP%/aitb-docker-e2e-<ts>-<rand> 下运行，不触碰任何真实数据目录、
// 全局配置或 ~/.ai-toolbox/control.json；所有子进程都只按本脚本记录的 PID 终止。

import { spawn, spawnSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { DatabaseSync } from 'node:sqlite';

const projectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const skipBuild = process.argv.includes('--skip-build');
const isWindows = process.platform === 'win32';
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const randomHex = (bytes = 3) => crypto.randomBytes(bytes).toString('hex');

const serverBinary = path.join(
  projectRoot,
  'tauri',
  'target',
  'debug',
  isWindows ? 'ai-toolbox-server.exe' : 'ai-toolbox-server',
);
const uiDirCandidates = [path.join(projectRoot, 'dist-web'), path.join(projectRoot, 'dist')];

const tempRoot = path.join(
  os.tmpdir(),
  `aitb-docker-e2e-${Date.now()}-${randomHex(3)}`,
);
const dataDir = path.join(tempRoot, 'data');
const controlFile = path.join(tempRoot, 'control.json');
const chromeProfileDir = path.join(tempRoot, 'chrome-profile');
const backupPassword = `E2e-${randomHex(8)}!`;
const adminUsername = 'e2e-admin';
const adminPassword = `E2ePassw0rd!${randomHex(2)}`;

const results = [];
const activeChildren = new Map(); // pid -> { child, label, exited }

function fail(message) {
  throw new Error(message);
}

function assert(condition, message) {
  if (!condition) {
    throw new Error(message);
  }
}

function findUiDir() {
  for (const candidate of uiDirCandidates) {
    if (fs.existsSync(path.join(candidate, 'index.html'))) {
      return candidate;
    }
  }
  return null;
}

function runBuildCommand(label, command, args) {
  console.log(`[build] ${label}: ${command} ${args.join(' ')}`);
  const result = spawnSync(command, args, {
    cwd: projectRoot,
    stdio: 'inherit',
    windowsHide: true,
  });
  if (result.error) {
    fail(`${label} 启动失败: ${result.error.message}`);
  }
  if (result.status !== 0) {
    fail(`${label} 失败，退出码 ${result.status}`);
  }
}

function ensureBuild() {
  if (skipBuild && fs.existsSync(serverBinary) && findUiDir()) {
    return;
  }
  if (!fs.existsSync(serverBinary)) {
    runBuildCommand(
      '构建 ai-toolbox-server',
      'cargo',
      ['build', '--manifest-path', 'tauri/Cargo.toml', '-p', 'ai-toolbox-server'],
    );
  } else if (!skipBuild) {
    runBuildCommand(
      '构建 ai-toolbox-server',
      'cargo',
      ['build', '--manifest-path', 'tauri/Cargo.toml', '-p', 'ai-toolbox-server'],
    );
  }
  if (!findUiDir()) {
    runBuildCommand('构建 Web 前端 (dist-web)', process.execPath, ['scripts/build-web.mjs']);
  }
  if (!fs.existsSync(serverBinary)) {
    fail(`未找到 server 可执行文件: ${serverBinary}`);
  }
}

function findBrowserExecutable() {
  const candidates = [
    process.env.CHROME_PATH,
    'C:/Program Files/Google/Chrome/Application/chrome.exe',
    'C:/Program Files (x86)/Google/Chrome/Application/chrome.exe',
    path.join(process.env.LOCALAPPDATA ?? '', 'Google/Chrome/Application/chrome.exe'),
    'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    'C:/Program Files/Microsoft/Edge/Application/msedge.exe',
    '/usr/bin/google-chrome',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  ].filter(Boolean);
  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) {
      return candidate;
    }
  }
  fail('未找到 Chrome/Edge 可执行文件；可通过 CHROME_PATH 环境变量指定。');
}

function findFreePort() {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.unref();
    server.on('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const address = server.address();
      const port = typeof address === 'object' && address ? address.port : 0;
      server.close((error) => (error ? reject(error) : resolve(port)));
    });
  });
}

function buildIsolatedEnv(overrides = {}) {
  const dirs = {
    home: path.join(tempRoot, 'home'),
    appdata: path.join(tempRoot, 'appdata'),
    localappdata: path.join(tempRoot, 'localappdata'),
    tmp: path.join(tempRoot, 'tmp'),
    codexHome: path.join(tempRoot, 'codex-home'),
  };
  for (const dir of Object.values(dirs)) {
    fs.mkdirSync(dir, { recursive: true });
  }
  return {
    ...process.env,
    HOME: dirs.home,
    APPDATA: dirs.appdata,
    LOCALAPPDATA: dirs.localappdata,
    TEMP: dirs.tmp,
    TMP: dirs.tmp,
    CODEX_HOME: dirs.codexHome,
    AI_TOOLBOX_DATA_DIR: dataDir,
    AI_TOOLBOX_CONTROL_FILE: controlFile,
    ...overrides,
  };
}

function killProcessTree(pid) {
  if (!pid) return;
  if (isWindows) {
    spawnSync('taskkill', ['/PID', String(pid), '/T', '/F'], {
      stdio: 'ignore',
      windowsHide: true,
    });
  } else {
    try {
      process.kill(pid, 'SIGKILL');
    } catch {
      // ignore
    }
  }
}

async function stopChild(entry, { timeoutMs = 8000 } = {}) {
  if (!entry || entry.exited) return;
  const { child } = entry;
  await new Promise((resolve) => {
    let settled = false;
    const finish = () => {
      if (settled) return;
      settled = true;
      resolve();
    };
    child.once('exit', finish);
    try {
      child.kill();
    } catch {
      // ignore
    }
    setTimeout(() => {
      if (!settled) {
        killProcessTree(child.pid);
        setTimeout(finish, 500);
      }
    }, Math.min(timeoutMs, 3000));
    setTimeout(finish, timeoutMs + 3000);
  });
  if (!entry.exited) {
    entry.exited = true;
  }
}

function spawnTracked(command, args, { env, label, cwd = projectRoot, stdio = 'ignore' } = {}) {
  const child = spawn(command, args, {
    cwd,
    env,
    stdio,
    windowsHide: true,
  });
  const entry = { child, label, exited: false, exitInfo: null };
  child.on('exit', (code, signal) => {
    entry.exited = true;
    entry.exitInfo = { code, signal };
  });
  child.on('error', (error) => {
    entry.exited = true;
    entry.exitInfo = { code: -1, signal: null, error: error.message };
  });
  activeChildren.set(child.pid, entry);
  return entry;
}

function spawnServer(envOverrides, label) {
  const logPath = path.join(tempRoot, `${label}.log`);
  const logFd = fs.openSync(logPath, 'a');
  const entry = spawnTracked(serverBinary, ['serve'], {
    env: buildIsolatedEnv(envOverrides),
    label,
    stdio: ['ignore', logFd, logFd],
  });
  entry.logPath = logPath;
  entry.child.on('exit', () => {
    try {
      fs.closeSync(logFd);
    } catch {
      // ignore
    }
  });
  return entry;
}

function readLogTail(logPath, maxChars = 1200) {
  try {
    const content = fs.readFileSync(logPath, 'utf8');
    return content.slice(-maxChars).replace(/\s+/g, ' ').trim();
  } catch {
    return '';
  }
}

async function waitForHttpReady(url, serverEntry, label, timeoutMs = 60000) {
  const deadline = Date.now() + timeoutMs;
  let lastError = null;
  while (Date.now() < deadline) {
    if (serverEntry?.exited) {
      fail(
        `${label} 提前退出 (${JSON.stringify(serverEntry.exitInfo)}). log: ${readLogTail(serverEntry.logPath)}`,
      );
    }
    try {
      const response = await fetch(url, { signal: AbortSignal.timeout(1500) });
      if (response.status === 200) {
        return;
      }
      lastError = new Error(`HTTP ${response.status}`);
    } catch (error) {
      lastError = error;
    }
    await sleep(300);
  }
  fail(
    `等待 ${label} 就绪超时 (${url}): ${lastError?.message ?? 'unknown'}. log: ${readLogTail(serverEntry?.logPath)}`,
  );
}

async function waitFor(predicate, { timeoutMs = 30000, intervalMs = 250, label = 'condition' } = {}) {
  const deadline = Date.now() + timeoutMs;
  let lastError = null;
  while (Date.now() < deadline) {
    try {
      const value = await predicate();
      if (value) return value;
    } catch (error) {
      lastError = error;
    }
    await sleep(intervalMs);
  }
  throw new Error(
    `等待超时: ${label}${lastError ? ` (最后错误: ${lastError.message})` : ''}`,
  );
}

async function httpRequest(url, { method = 'GET', headers = {}, body, timeoutMs = 30000 } = {}) {
  const response = await fetch(url, {
    method,
    headers,
    body,
    signal: AbortSignal.timeout(timeoutMs),
  });
  const text = await response.text();
  let json = null;
  try {
    json = text ? JSON.parse(text) : null;
  } catch {
    json = null;
  }
  return { status: response.status, headers: response.headers, text, json };
}

class CdpConnection {
  constructor(socket) {
    this.socket = socket;
    this.nextId = 0;
    this.pending = new Map();
    this.listeners = new Map();
    this.closed = false;
    socket.addEventListener('message', (event) => {
      let payload;
      try {
        const text =
          typeof event.data === 'string'
            ? event.data
            : Buffer.from(event.data).toString('utf8');
        payload = JSON.parse(text);
      } catch {
        return;
      }
      if (payload.id !== undefined) {
        const pending = this.pending.get(payload.id);
        if (!pending) return;
        this.pending.delete(payload.id);
        clearTimeout(pending.timer);
        if (payload.error) {
          pending.reject(
            new Error(`${pending.method} 失败: ${JSON.stringify(payload.error)}`),
          );
        } else {
          pending.resolve(payload.result);
        }
        return;
      }
      const handlers = this.listeners.get(payload.method);
      if (handlers) {
        for (const handler of handlers) {
          try {
            handler(payload.params ?? {});
          } catch {
            // ignore listener errors
          }
        }
      }
    });
    socket.addEventListener('close', () => {
      this.closed = true;
      for (const pending of this.pending.values()) {
        clearTimeout(pending.timer);
        pending.reject(new Error(`CDP 连接已关闭 (${pending.method})`));
      }
      this.pending.clear();
    });
  }

  static async connect(url, timeoutMs = 15000) {
    const socket = new WebSocket(url);
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('CDP WebSocket 连接超时')), timeoutMs);
      socket.addEventListener(
        'open',
        () => {
          clearTimeout(timer);
          resolve();
        },
        { once: true },
      );
      socket.addEventListener(
        'error',
        () => {
          clearTimeout(timer);
          reject(new Error('CDP WebSocket 连接失败'));
        },
        { once: true },
      );
    });
    return new CdpConnection(socket);
  }

  on(method, handler) {
    if (!this.listeners.has(method)) this.listeners.set(method, []);
    this.listeners.get(method).push(handler);
  }

  send(method, params = {}, timeoutMs = 30000) {
    if (this.closed) {
      return Promise.reject(new Error('CDP 连接已关闭'));
    }
    return new Promise((resolve, reject) => {
      const id = ++this.nextId;
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`CDP 超时: ${method}`));
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timer, method });
      try {
        this.socket.send(JSON.stringify({ id, method, params }));
      } catch (error) {
        clearTimeout(timer);
        this.pending.delete(id);
        reject(error);
      }
    });
  }

  async evaluate(expression, { awaitPromise = true, timeoutMs = 30000 } = {}) {
    const result = await this.send(
      'Runtime.evaluate',
      {
        expression,
        returnByValue: true,
        awaitPromise,
        userGesture: true,
      },
      timeoutMs,
    );
    if (result.exceptionDetails) {
      const description =
        result.exceptionDetails.exception?.description ??
        result.exceptionDetails.text ??
        'unknown evaluate exception';
      throw new Error(description);
    }
    return result.result?.value;
  }

  async evaluateJson(expression, options) {
    const value = await this.evaluate(`JSON.stringify(${expression})`, options);
    return value === undefined ? undefined : JSON.parse(value);
  }

  close() {
    try {
      this.socket.close();
    } catch {
      // ignore
    }
  }
}

async function startMockUpstream() {
  const requests = [];
  const server = http.createServer((request, response) => {
    const chunks = [];
    request.on('data', (chunk) => chunks.push(chunk));
    request.on('end', () => {
      const bodyText = Buffer.concat(chunks).toString('utf8');
      let bodyJson = null;
      try {
        bodyJson = JSON.parse(bodyText);
      } catch {
        bodyJson = null;
      }
      const record = {
        method: request.method,
        url: request.url,
        headers: request.headers,
        bodyText,
        bodyJson,
      };
      requests.push(record);

      if (request.method !== 'POST' || !String(request.url).includes('/chat/completions')) {
        response.writeHead(404, { 'Content-Type': 'application/json' });
        response.end(JSON.stringify({ error: 'not_found' }));
        return;
      }

      if (bodyJson?.stream === true) {
        response.writeHead(200, {
          'Content-Type': 'text/event-stream; charset=utf-8',
          'Cache-Control': 'no-cache',
          Connection: 'keep-alive',
        });
        const frames = [
          {
            id: 'chatcmpl-e2e-stream',
            object: 'chat.completion.chunk',
            created: 1,
            model: 'vendor-model',
            choices: [
              { index: 0, delta: { role: 'assistant', content: 'Hello' }, finish_reason: null },
            ],
          },
          {
            id: 'chatcmpl-e2e-stream',
            object: 'chat.completion.chunk',
            created: 1,
            model: 'vendor-model',
            choices: [{ index: 0, delta: { content: ' from' }, finish_reason: null }],
          },
          {
            id: 'chatcmpl-e2e-stream',
            object: 'chat.completion.chunk',
            created: 1,
            model: 'vendor-model',
            choices: [{ index: 0, delta: { content: ' mock' }, finish_reason: null }],
          },
          {
            id: 'chatcmpl-e2e-stream',
            object: 'chat.completion.chunk',
            created: 1,
            model: 'vendor-model',
            choices: [{ index: 0, delta: {}, finish_reason: 'stop' }],
          },
        ];
        let index = 0;
        const writeNext = () => {
          if (index < frames.length) {
            response.write(`data: ${JSON.stringify(frames[index])}\n\n`);
            index += 1;
            setTimeout(writeNext, 35);
          } else {
            response.end('data: [DONE]\n\n');
          }
        };
        writeNext();
      } else {
        const payload = {
          id: 'chatcmpl-e2e',
          object: 'chat.completion',
          created: 1,
          model: 'vendor-model',
          choices: [
            {
              index: 0,
              message: { role: 'assistant', content: 'ok from mock' },
              finish_reason: 'stop',
            },
          ],
          usage: { prompt_tokens: 5, completion_tokens: 3, total_tokens: 8 },
        };
        const text = JSON.stringify(payload);
        response.writeHead(200, {
          'Content-Type': 'application/json',
          'Content-Length': Buffer.byteLength(text),
        });
        response.end(text);
      }
    });
  });

  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const address = server.address();
  const port = typeof address === 'object' && address ? address.port : 0;
  return {
    server,
    port,
    baseUrl: `http://127.0.0.1:${port}`,
    requests,
    async close() {
      server.closeAllConnections?.();
      await new Promise((resolve) => server.close(() => resolve()));
    },
  };
}

async function startOAuthCallbackServer() {
  const received = [];
  const server = http.createServer((request, response) => {
    received.push({ method: request.method, url: request.url });
    response.writeHead(200, { 'Content-Type': 'text/plain' });
    response.end('signed-in');
  });
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const address = server.address();
  const port = typeof address === 'object' && address ? address.port : 0;
  return {
    server,
    port,
    received,
    async close() {
      server.closeAllConnections?.();
      await new Promise((resolve) => server.close(() => resolve()));
    },
  };
}

async function launchChrome() {
  const executable = findBrowserExecutable();
  const cdpPort = await findFreePort();
  fs.mkdirSync(chromeProfileDir, { recursive: true });
  const args = [
    '--headless=new',
    `--remote-debugging-port=${cdpPort}`,
    '--remote-allow-origins=*',
    `--user-data-dir=${chromeProfileDir}`,
    '--no-first-run',
    '--no-default-browser-check',
    '--disable-gpu',
    '--disable-extensions',
    '--disable-background-networking',
    '--disable-sync',
    '--window-size=1440,960',
    '--lang=en-US',
    'about:blank',
  ];
  const entry = spawnTracked(executable, args, {
    env: buildIsolatedEnv(),
    label: 'chrome',
    stdio: 'ignore',
  });
  const target = await waitFor(
    async () => {
      if (entry.exited) {
        fail(`Chrome 提前退出: ${JSON.stringify(entry.exitInfo)}`);
      }
      const response = await fetch(`http://127.0.0.1:${cdpPort}/json/list`, {
        signal: AbortSignal.timeout(1000),
      });
      if (!response.ok) return null;
      const list = await response.json();
      return list.find((item) => item.type === 'page' && item.webSocketDebuggerUrl) ?? null;
    },
    { timeoutMs: 30000, label: 'Chrome CDP page target' },
  );
  const cdp = await CdpConnection.connect(target.webSocketDebuggerUrl);
  await cdp.send('Page.enable');
  await cdp.send('Runtime.enable');
  await cdp.send('Network.enable');
  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width: 1440,
    height: 960,
    deviceScaleFactor: 1,
    mobile: false,
  });
  const consoleErrors = [];
  const exceptions = [];
  const networkResponses = [];
  const notFoundResponses = [];
  cdp.on('Runtime.consoleAPICalled', (params) => {
    if (params.type !== 'error') return;
    const text = (params.args ?? [])
      .map((arg) => (arg.value !== undefined ? String(arg.value) : arg.description ?? arg.type ?? ''))
      .join(' ');
    consoleErrors.push(text);
  });
  cdp.on('Runtime.exceptionThrown', (params) => {
    const details = params.exceptionDetails ?? {};
    exceptions.push(details.exception?.description ?? details.text ?? 'unknown exception');
  });
  cdp.on('Network.responseReceived', (params) => {
    const response = params.response ?? {};
    const headers = response.headers ?? {};
    const contentTypeEntry = Object.entries(headers).find(
      ([name]) => name.toLowerCase() === 'content-type',
    );
    const entryInfo = {
      url: response.url ?? '',
      status: response.status ?? 0,
      mimeType: response.mimeType ?? '',
      contentType: contentTypeEntry ? String(contentTypeEntry[1] ?? '') : '',
      type: params.type ?? '',
    };
    networkResponses.push(entryInfo);
    if (entryInfo.status === 404) {
      notFoundResponses.push({ url: entryInfo.url, type: entryInfo.type });
    }
  });
  await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
    source: `
      window.__e2eRuntimeErrors = [];
      window.__e2eLoadToken = Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 10);
      window.addEventListener('error', (event) => {
        window.__e2eRuntimeErrors.push(String(event.message || event.error));
      });
      window.addEventListener('unhandledrejection', (event) => {
        window.__e2eRuntimeErrors.push('unhandledrejection: ' + String(event.reason));
      });
    `,
  });
  return {
    entry,
    cdp,
    consoleErrors,
    exceptions,
    networkResponses,
    notFoundResponses,
    executable,
    cdpPort,
  };
}

async function readBrowserSnapshot(cdp) {
  return cdp.evaluateJson(`(() => {
    const header = document.querySelector('header');
    const actions = header ? header.querySelector('[class*="actionsArea"]') : null;
    const toolbarItems = actions
      ? [...actions.children]
          .filter((element) => element.innerText.trim().length > 0)
          .map((element) => element.innerText.trim())
      : [];
    const tabs = [...document.querySelectorAll('.ant-tabs-tab')].map((element) =>
      element.innerText.trim(),
    );
    const bodyText = document.body ? document.body.innerText : '';
    return {
      path: location.pathname,
      rootLength: document.getElementById('root')
        ? document.getElementById('root').innerHTML.length
        : 0,
      mainLength: document.querySelector('main')
        ? document.querySelector('main').innerText.trim().length
        : 0,
      bodyText: bodyText.slice(0, 1500),
      toolbarItems,
      tabs,
      hasPasswordInput: Boolean(document.querySelector('input[type="password"]')),
      loginPageMarkers: /Create admin account|Sign in to panel|初始化管理员账号|登录管理面板/.test(bodyText),
    };
  })()`);
}

async function setupPanelInBrowser(cdp, baseUrl) {
  await cdp.send('Page.navigate', { url: `${baseUrl}/` });
  await waitFor(
    async () => {
      const state = await cdp.evaluateJson(`({
        ready: document.readyState,
        hasForm: Boolean(document.querySelector('input[autocomplete="username"]') && document.querySelector('form button[type="submit"]')),
        passwordInputs: document.querySelectorAll('input[type="password"]').length,
        bodyText: document.body ? document.body.innerText.slice(0, 400) : '',
      })`);
      return state.hasForm && state.ready !== 'loading' ? state : null;
    },
    { timeoutMs: 30000, label: '首次注册管理员表单' },
  );

  const filled = await cdp.evaluateJson(`(() => {
    const setValue = (element, value) => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
      setter.call(element, value);
      element.dispatchEvent(new Event('input', { bubbles: true }));
      element.dispatchEvent(new Event('change', { bubbles: true }));
    };
    const usernameInput = document.querySelector('input[autocomplete="username"]');
    const passwordInputs = [...document.querySelectorAll('input[type="password"]')];
    if (!usernameInput || passwordInputs.length < 2) {
      return { ok: false, reason: '注册表单输入框数量不符', count: passwordInputs.length };
    }
    setValue(usernameInput, ${JSON.stringify(adminUsername)});
    setValue(passwordInputs[0], ${JSON.stringify(adminPassword)});
    setValue(passwordInputs[1], ${JSON.stringify(adminPassword)});
    const button = document.querySelector('form button[type="submit"]');
    if (!button) return { ok: false, reason: '未找到提交按钮' };
    button.click();
    return { ok: true };
  })()`);
  assert(filled?.ok, `填写面板注册表单失败: ${filled?.reason ?? 'unknown'}`);

  let lastSnapshot = null;
  const deadline = Date.now() + 30000;
  while (Date.now() < deadline) {
    try {
      lastSnapshot = await readBrowserSnapshot(cdp);
      if (lastSnapshot.path.startsWith('/gateway') && lastSnapshot.mainLength > 0) {
        return lastSnapshot;
      }
    } catch {
      // 页面跳转期间 evaluate 可能短暂失败
    }
    await sleep(300);
  }
  throw new Error(
    `注册管理员后未自动跳转到 /gateway 或页面空白: path=${lastSnapshot?.path ?? '?'} body=${(lastSnapshot?.bodyText ?? '').slice(0, 300)}`,
  );
}

async function stopAllTrackedChildren() {
  const entries = [...activeChildren.values()];
  for (const entry of entries) {
    await stopChild(entry);
  }
}

async function removeTempRoot() {
  for (let attempt = 0; attempt < 5; attempt += 1) {
    try {
      fs.rmSync(tempRoot, { recursive: true, force: true, maxRetries: 5, retryDelay: 300 });
    } catch {
      // 重试
    }
    if (!fs.existsSync(tempRoot)) return true;
    await sleep(500);
  }
  return !fs.existsSync(tempRoot);
}

function printSummary() {
  console.log('\n================ Headless / Docker E2E Summary ================');
  for (const result of results) {
    const status = result.ok ? 'PASS' : 'FAIL';
    const rawDetail = result.detail ? result.detail.replace(/\s+/g, ' ').trim() : '';
    const detail = rawDetail ? `  — ${rawDetail.slice(0, 500)}${rawDetail.length > 500 ? '…' : ''}` : '';
    console.log(`[${status}] ${result.id} ${result.title}${detail}`);
  }
  const passed = results.filter((result) => result.ok).length;
  console.log(`--------------------------------------------------------------`);
  console.log(`通过 ${passed}/${results.length}`);
}

// 在任何 server 启动前预置隔离数据库中的网关设置：关闭本地会话用量扫描
// （session_import 会读取真实用户目录下的 CLI 会话记录；本脚本必须完全隔离）。
function preseedIsolatedDatabase() {
  const databasePath = path.join(dataDir, 'ai-toolbox.db');
  const database = new DatabaseSync(databasePath);
  try {
    database.exec(`
      CREATE TABLE IF NOT EXISTS proxy_gateway_settings (
        id TEXT PRIMARY KEY NOT NULL,
        data BLOB NOT NULL CHECK (json_valid(data, 4)),
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
      );
    `);
    const now = new Date().toISOString();
    database
      .prepare(
        "INSERT OR REPLACE INTO proxy_gateway_settings (id, data, created_at, updated_at) VALUES ('gateway', jsonb(?), ?, ?)",
      )
      .run(JSON.stringify({ session_usage_enabled: false }), now, now);
  } finally {
    database.close();
  }
}

async function main() {
  ensureBuild();
  const uiDir = findUiDir();
  assert(uiDir, '未找到可用的 Web 前端构建产物 (dist-web 或 dist)');
  fs.mkdirSync(tempRoot, { recursive: true });
  fs.mkdirSync(dataDir, { recursive: true });
  preseedIsolatedDatabase();

  const shared = {
    singlePort: null,
    baseUrl: null,
    panelToken: null,
    mock: null,
    oauth: null,
    chrome: null,
    server1: null,
    server2: null,
    channelId: null,
    globalKey: null,
    restrictedKey: null,
    credentialsPath: path.join(dataDir, 'plugins', 'keys', 'credentials.enc'),
    masterKeyPath: path.join(dataDir, 'plugins', 'keys', 'master.key'),
    databasePath: path.join(dataDir, 'ai-toolbox.db'),
  };

  const rpc = async (command, args = {}, { timeoutMs = 60000 } = {}) => {
    const response = await httpRequest(`${shared.baseUrl}/_rpc/invoke/${command}`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        'x-panel-token': shared.panelToken,
      },
      body: JSON.stringify(args),
      timeoutMs,
    });
    assert(response.status === 200, `RPC ${command} HTTP ${response.status}: ${response.text.slice(0, 300)}`);
    assert(response.json?.ok === true, `RPC ${command} 返回失败: ${JSON.stringify(response.json).slice(0, 300)}`);
    return response.json.data;
  };

  const readRequestLogRows = () => {
    const database = new DatabaseSync(shared.databasePath);
    try {
      database.exec('PRAGMA busy_timeout = 3000;');
      const rows = database
        .prepare(
          "SELECT request_id, status_code, is_streaming, model, request_model, route_name, path, provider_id FROM proxy_request_logs WHERE COALESCE(data_source, 'proxy') <> 'session' ORDER BY created_at ASC, request_id ASC",
        )
        .all();
      return rows.map((row) => ({ ...row }));
    } finally {
      database.close();
    }
  };

  const readRequestLogDiagnostics = () => {
    try {
      const database = new DatabaseSync(shared.databasePath);
      try {
        database.exec('PRAGMA busy_timeout = 3000;');
        const tables = database
          .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'proxy%' ORDER BY name")
          .all()
          .map((row) => row.name);
        const totalRow = database.prepare('SELECT COUNT(*) AS count FROM proxy_request_logs').get();
        const latestRows = database
          .prepare('SELECT request_id, app_type, status_code, is_streaming, data_source FROM proxy_request_logs ORDER BY created_at DESC LIMIT 6')
          .all()
          .map((row) => ({ ...row }));
        const settingsRow = database
          .prepare("SELECT CAST(data AS TEXT) AS data FROM proxy_gateway_settings WHERE id = 'gateway'")
          .get();
        return JSON.stringify({
          tables,
          total: totalRow?.count,
          latestRows,
          settings: settingsRow?.data?.slice(0, 500) ?? null,
        });
      } finally {
        database.close();
      }
    } catch (error) {
      return `diagnostics failed: ${error.message}`;
    }
  };

  const buildServerEnv = (portOverrides, extra = {}) => ({
    AI_TOOLBOX_HOST: '127.0.0.1',
    AI_TOOLBOX_UI_DIR: uiDir,
    AI_TOOLBOX_TRUSTED_PROXIES: '127.0.0.1/32',
    AI_TOOLBOX_PUBLIC_URL: 'https://e2e.example.com',
    AI_TOOLBOX_IS_DOCKER: '1',
    ...portOverrides,
    ...extra,
  });

  const steps = [
    {
      id: '01',
      title: '单端口 ai-toolbox-server + 本地 mock OpenAI 上游启动',
      async run() {
        shared.mock = await startMockUpstream();
        shared.singlePort = await findFreePort();
        shared.baseUrl = `http://127.0.0.1:${shared.singlePort}`;
        shared.server1 = spawnServer(
          buildServerEnv({ AI_TOOLBOX_GATEWAY_PORT: String(shared.singlePort) }),
          'server-single',
        );
        await waitForHttpReady(`${shared.baseUrl}/health`, shared.server1, '单端口 server');
        return `单端口=${shared.singlePort}, mock上游=${shared.mock.port}`;
      },
    },
    {
      id: '02',
      title: 'GET /health 200 + ai-toolbox-server healthcheck 退出码 0',
      async run() {
        const health = await httpRequest(`${shared.baseUrl}/health`);
        assert(health.status === 200, `/health 期望 200，实际 ${health.status}`);
        assert(health.json && typeof health.json === 'object', '/health 响应不是 JSON');
        const healthcheck = spawnSync(serverBinary, ['healthcheck'], {
          env: buildIsolatedEnv({
            AI_TOOLBOX_HOST: '127.0.0.1',
            AI_TOOLBOX_GATEWAY_PORT: String(shared.singlePort),
          }),
          encoding: 'utf8',
          timeout: 30000,
          windowsHide: true,
        });
        assert(
          healthcheck.status === 0,
          `healthcheck 退出码 ${healthcheck.status}: ${(healthcheck.stderr || healthcheck.stdout || '').trim()}`,
        );
        return `health HTTP 200, healthcheck exit 0`;
      },
    },
    {
      id: '03',
      title: 'Chrome 首访注册管理员 → 自动跳转 /gateway、顶栏默认 6 项/隐藏 16 CLI、console.error=0',
      async run() {
        shared.chrome = await launchChrome();
        const snapshot = await setupPanelInBrowser(shared.chrome.cdp, shared.baseUrl);
        assert(snapshot.rootLength > 200, `页面根节点为空: rootLength=${snapshot.rootLength}`);
        assert(!snapshot.loginPageMarkers, `仍出现 Web 登录/初始化页标记: ${snapshot.bodyText.slice(0, 120)}`);
        assert(!snapshot.hasPasswordInput, '登录后页面仍存在密码输入框');
        assert(snapshot.path.startsWith('/gateway'), `期望落地 /gateway，实际 ${snapshot.path}`);
        assert(snapshot.mainLength > 0, '主内容区空白');

        const toolbarItems = snapshot.toolbarItems;
        const moduleItems = toolbarItems.filter(
          (item) => !/^(Settings|设置)$/.test(item),
        );
        assert(
          snapshot.tabs.length === 0,
          `顶栏不应显示本机 CLI Tab，实际数量 ${snapshot.tabs.length}: ${snapshot.tabs.join(',')}`,
        );
        assert(
          moduleItems.length === 6,
          `顶栏默认应有 6 个模块项，实际 ${moduleItems.length}: ${JSON.stringify(toolbarItems)}`,
        );
        const hasItem = (pattern) => moduleItems.some((item) => pattern.test(item));
        assert(hasItem(/SSH/i), `顶栏缺少 SSH: ${JSON.stringify(toolbarItems)}`);
        assert(hasItem(/Skills/i), `顶栏缺少 Skills: ${JSON.stringify(toolbarItems)}`);
        assert(hasItem(/MCP/i), `顶栏缺少 MCP: ${JSON.stringify(toolbarItems)}`);
        assert(hasItem(/Gateway|网关/i), `顶栏缺少 Gateway/网关: ${JSON.stringify(toolbarItems)}`);
        assert(hasItem(/Plugins|插件/i), `顶栏缺少 Plugins/插件: ${JSON.stringify(toolbarItems)}`);
        assert(hasItem(/Image/i), `顶栏缺少 Image: ${JSON.stringify(toolbarItems)}`);
        assert(!hasItem(/WSL/i), `Server 顶栏不应显示 WSL: ${JSON.stringify(toolbarItems)}`);

        const login = await httpRequest(`${shared.baseUrl}/api/panel/login`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ username: adminUsername, password: adminPassword }),
        });
        assert(
          login.status === 200 && login.json?.ok === true && typeof login.json.token === 'string',
          `面板登录失败: HTTP ${login.status} ${login.text.slice(0, 200)}`,
        );
        shared.panelToken = login.json.token;
        return `path=${snapshot.path}, 顶栏模块=${JSON.stringify(moduleItems)}, CLI tabs=${snapshot.tabs.length}, 首屏 console.error 待全程结束复核`;
      },
    },
    {
      id: '04',
      title: '单端口 LLM 转发：Fail-Closed 401（上游 0 请求）→ 非流式 200 → SSE 多帧 200 → DB 两行记录',
      async run() {
        const channel = await rpc('plugins_create_custom_channel', {
          input: {
            name: 'e2e-custom-channel',
            protocol: 'openai-chat',
            baseUrl: shared.mock.baseUrl,
            apiKey: 'sk-upstream-e2e',
            models: [
              { id: 'public-model', name: 'Public Model', apiId: 'vendor-model' },
            ],
            enabled: true,
          },
        });
        assert(typeof channel?.id === 'string' && channel.id.length > 0, '创建自定义渠道未返回 id');
        shared.channelId = channel.id;

        const route = await rpc('plugins_model_routes_upsert', {
          input: {
            modelId: 'e2e-smart-model',
            displayName: 'E2E Smart Model',
            loadBalancerStrategy: 'failover',
            enabled: true,
            targets: [
              {
                providerId: shared.channelId,
                targetModel: 'public-model',
                priority: 0,
                weight: 100,
                enabled: true,
              },
            ],
          },
        });
        assert(route?.model_id || route?.modelId, '创建模型路由未返回记录');

        const globalKeyResult = await rpc('plugins_create_api_key', {
          input: { name: 'e2e-global-key', enabled: true },
        });
        shared.globalKey = globalKeyResult?.secretKey;
        assert(
          typeof shared.globalKey === 'string' && shared.globalKey.startsWith('sk-atb-'),
          `全局 API Key 前缀异常: ${String(shared.globalKey).slice(0, 8)}...`,
        );

        const restrictedKeyResult = await rpc('plugins_create_api_key', {
          input: {
            name: 'e2e-channel-scoped-key',
            allowedChannelIds: [shared.channelId],
            enabled: true,
          },
        });
        shared.restrictedKey = restrictedKeyResult?.secretKey;
        assert(
          typeof shared.restrictedKey === 'string' && shared.restrictedKey.startsWith('sk-atb-'),
          '渠道受限 API Key 未生成',
        );

        const gatewayEndpoint = `${shared.baseUrl}/plugin/model-router/v1/chat/completions`;
        const baseHeaders = { 'Content-Type': 'application/json', 'X-Forwarded-For': '203.0.113.55' };

        // 无 Key：Fail-Closed 401，上游 0 请求
        const noKeyResponse = await httpRequest(gatewayEndpoint, {
          method: 'POST',
          headers: baseHeaders,
          body: JSON.stringify({
            model: 'e2e-smart-model',
            messages: [{ role: 'user', content: 'hello no key' }],
          }),
        });
        assert(noKeyResponse.status === 401, `无 Key 期望 401，实际 ${noKeyResponse.status}: ${noKeyResponse.text.slice(0, 200)}`);
        assert(
          noKeyResponse.json?.error === 'invalid_api_key',
          `无 Key 401 响应体异常: ${noKeyResponse.text.slice(0, 200)}`,
        );
        assert(shared.mock.requests.length === 0, `无 Key 请求不应到达上游，实际上游请求数 ${shared.mock.requests.length}`);

        // 带全局 Key 非流式 → 200
        const nonStreamResponse = await httpRequest(gatewayEndpoint, {
          method: 'POST',
          headers: { ...baseHeaders, Authorization: `Bearer ${shared.globalKey}` },
          body: JSON.stringify({
            model: 'e2e-smart-model',
            messages: [{ role: 'user', content: 'hello non-stream' }],
          }),
        });
        assert(
          nonStreamResponse.status === 200,
          `非流式转发期望 200，实际 ${nonStreamResponse.status}: ${nonStreamResponse.text.slice(0, 300)}`,
        );
        assert(
          Array.isArray(nonStreamResponse.json?.choices),
          `非流式响应缺少 choices: ${nonStreamResponse.text.slice(0, 200)}`,
        );
        assert(shared.mock.requests.length === 1, `非流式后上游请求数期望 1，实际 ${shared.mock.requests.length}`);
        const firstUpstreamRequest = shared.mock.requests[0];
        assert(
          firstUpstreamRequest.url?.includes('/chat/completions'),
          `上游请求路径异常: ${firstUpstreamRequest.url}`,
        );
        assert(
          firstUpstreamRequest.bodyJson?.model === 'vendor-model',
          `上游模型名应映射为 vendor-model，实际 ${JSON.stringify(firstUpstreamRequest.bodyJson?.model)}`,
        );

        // 带全局 Key SSE 流式 → 200 多帧增量
        const streamResponse = await fetch(gatewayEndpoint, {
          method: 'POST',
          headers: { ...baseHeaders, Authorization: `Bearer ${shared.globalKey}` },
          body: JSON.stringify({
            model: 'e2e-smart-model',
            stream: true,
            messages: [{ role: 'user', content: 'hello stream' }],
          }),
          signal: AbortSignal.timeout(30000),
        });
        assert(streamResponse.status === 200, `SSE 转发期望 200，实际 ${streamResponse.status}`);
        const streamContentType = streamResponse.headers.get('content-type') ?? '';
        assert(streamContentType.includes('text/event-stream'), `SSE Content-Type 异常: ${streamContentType}`);
        const reader = streamResponse.body.getReader();
        const decoder = new TextDecoder();
        let streamText = '';
        let readChunks = 0;
        while (true) {
          const { done, value } = await reader.read();
          if (done) break;
          readChunks += 1;
          streamText += decoder.decode(value, { stream: true });
        }
        streamText += decoder.decode();
        const sseFrames = (streamText.match(/^data:\s/gm) ?? []).length;
        assert(sseFrames >= 3, `SSE 期望多帧 data 事件，实际 ${sseFrames} 帧: ${streamText.slice(0, 300)}`);
        assert(streamText.includes('[DONE]'), 'SSE 响应缺少 [DONE] 终止帧');
        assert(shared.mock.requests.length === 2, `SSE 后上游请求数期望 2，实际 ${shared.mock.requests.length}`);
        assert(shared.mock.requests[1].bodyJson?.stream === true, '上游未收到 stream:true');
        assert(
          shared.mock.requests[1].bodyJson?.model === 'vendor-model',
          'SSE 上游模型名未映射为 vendor-model',
        );

        // 查数据库：实际表名为 proxy_request_logs（非提示词中的 proxy_gateway_request_logs）
        let rows;
        try {
          rows = await waitFor(
            () => {
              const currentRows = readRequestLogRows();
              return currentRows.length >= 2 ? currentRows : null;
            },
            { timeoutMs: 15000, intervalMs: 300, label: 'proxy_request_logs 写入 2 条记录' },
          );
        } catch (error) {
          throw new Error(`${error.message}; DB诊断=${readRequestLogDiagnostics()}`);
        }
        const briefRows = rows.map((row) => ({
          request_id: row.request_id,
          status_code: row.status_code,
          is_streaming: row.is_streaming,
          request_model: row.request_model,
          model: row.model,
          route_name: row.route_name,
          path: row.path,
          provider_id: row.provider_id,
        }));
        assert(
          rows.length === 2,
          `proxy_request_logs 期望恰好 2 条网关请求记录，实际 ${rows.length}: ${JSON.stringify(briefRows.slice(0, 5))}`,
        );
        const successRows = rows.filter((row) => Number(row.status_code) === 200);
        assert(successRows.length === 2, `proxy_request_logs 期望 2 条 200 记录: ${JSON.stringify(briefRows)}`);
        assert(
          successRows.some((row) => Number(row.is_streaming) === 1),
          `proxy_request_logs 缺少流式记录: ${JSON.stringify(briefRows)}`,
        );
        assert(
          successRows.some((row) => Number(row.is_streaming) === 0),
          `proxy_request_logs 缺少非流式记录: ${JSON.stringify(briefRows)}`,
        );
        return `401 上游0请求; 非流式200; SSE frames=${sseFrames} chunks=${readChunks}; 表 proxy_request_logs 记录数=${rows.length}`;
      },
    },
    {
      id: '05',
      title: '/mcp/plugins 渠道受限 Key 403 api_key_channel_forbidden；全局 Key 200',
      async run() {
        const mcpUrl = `${shared.baseUrl}/mcp/plugins`;
        const mcpBody = JSON.stringify({
          jsonrpc: '2.0',
          id: 1,
          method: 'initialize',
          params: {
            protocolVersion: '2025-03-26',
            capabilities: {},
            clientInfo: { name: 'aitb-e2e', version: '1.0.0' },
          },
        });
        const restricted = await httpRequest(mcpUrl, {
          method: 'POST',
          headers: {
            'Content-Type': 'application/json',
            Authorization: `Bearer ${shared.restrictedKey}`,
            'X-Forwarded-For': '203.0.113.55',
          },
          body: mcpBody,
        });
        assert(restricted.status === 403, `渠道受限 Key 调 /mcp/plugins 期望 403，实际 ${restricted.status}: ${restricted.text.slice(0, 200)}`);
        assert(
          restricted.json?.error === 'api_key_channel_forbidden',
          `403 错误码异常: ${restricted.text.slice(0, 200)}`,
        );

        const globalResponse = await httpRequest(mcpUrl, {
          method: 'POST',
          headers: {
            'Content-Type': 'application/json',
            Authorization: `Bearer ${shared.globalKey}`,
            'X-Forwarded-For': '203.0.113.55',
          },
          body: mcpBody,
        });
        assert(globalResponse.status === 200, `全局 Key 调 /mcp/plugins 期望 200，实际 ${globalResponse.status}: ${globalResponse.text.slice(0, 200)}`);
        assert(
          globalResponse.json?.result?.serverInfo?.name,
          `MCP initialize 响应缺少 serverInfo: ${globalResponse.text.slice(0, 200)}`,
        );
        return `restricted=403/api_key_channel_forbidden, global=200`;
      },
    },
    {
      id: '06',
      title: '网关热重启 proxy_gateway_restart 后继续 200 转发',
      async run() {
        const beforeCount = shared.mock.requests.length;
        const restartStatus = await rpc('proxy_gateway_restart', {}, { timeoutMs: 60000 });
        assert(restartStatus?.running === true, `网关重启后未运行: ${JSON.stringify(restartStatus).slice(0, 200)}`);
        const gatewayEndpoint = `${shared.baseUrl}/plugin/model-router/v1/chat/completions`;
        const response = await waitFor(
          async () => {
            const current = await httpRequest(gatewayEndpoint, {
              method: 'POST',
              headers: {
                'Content-Type': 'application/json',
                Authorization: `Bearer ${shared.globalKey}`,
                'X-Forwarded-For': '203.0.113.55',
              },
              body: JSON.stringify({
                model: 'e2e-smart-model',
                messages: [{ role: 'user', content: 'hello after restart' }],
              }),
            });
            if (current.status === 200) return current;
            if (current.status === 503) return null;
            throw new Error(`重启后转发异常 HTTP ${current.status}: ${current.text.slice(0, 200)}`);
          },
          { timeoutMs: 20000, intervalMs: 400, label: '网关重启后 200 转发' },
        );
        assert(Array.isArray(response.json?.choices), '重启后响应缺少 choices');
        assert(
          shared.mock.requests.length === beforeCount + 1,
          `重启后上游请求数期望 ${beforeCount + 1}，实际 ${shared.mock.requests.length}`,
        );
        return `restart running=true, 转发 HTTP 200`;
      },
    },
    {
      id: '07',
      title: 'FileCredentialStore 加密凭据 + 本地备份生成/下载 200 + master.key/ai-toolbox.db 403',
      async run() {
        const backupsDir = path.join(dataDir, 'backups');
        const outcome = await rpc('save_backup_settings', {
          payload: {
            backup_type: 'local',
            local_backup_path: backupsDir,
            backup_encryption_enabled: true,
            encryption_password: backupPassword,
          },
        });
        assert(
          outcome?.encryption?.enabled === true && outcome?.encryption?.has_password === true,
          `备份加密状态异常: ${JSON.stringify(outcome?.encryption)}`,
        );
        assert(fs.existsSync(shared.credentialsPath), `缺少加密凭据文件: ${shared.credentialsPath}`);
        assert(fs.existsSync(shared.masterKeyPath), `缺少 master.key: ${shared.masterKeyPath}`);
        const credentialBytes = fs.readFileSync(shared.credentialsPath);
        assert(
          credentialBytes.subarray(0, 8).toString('ascii') === 'AITBCR01',
          'credentials.enc 文件头不是 AITBCR01',
        );
        assert(
          !credentialBytes.includes(Buffer.from(backupPassword, 'utf8')),
          'credentials.enc 中出现了明文密码',
        );
        assert(fs.statSync(shared.masterKeyPath).size === 32, 'master.key 长度不是 32 字节');

        const backupPath = await rpc('backup_database', { backupPath: backupsDir });
        assert(typeof backupPath === 'string' && backupPath.length > 0, 'backup_database 未返回备份路径');
        const resolvedBackupPath = path.resolve(backupPath);
        assert(
          resolvedBackupPath.toLowerCase().startsWith(path.resolve(dataDir).toLowerCase() + path.sep),
          `备份文件不在隔离数据目录内: ${resolvedBackupPath}`,
        );
        assert(fs.existsSync(resolvedBackupPath), `备份文件不存在: ${resolvedBackupPath}`);
        assert(resolvedBackupPath.endsWith('.zip.enc'), `加密备份扩展名异常: ${resolvedBackupPath}`);
        const backupBytes = fs.readFileSync(resolvedBackupPath);
        assert(backupBytes.length > 0, '备份文件为空');

        const downloadResponse = await fetch(
          `${shared.baseUrl}/_rpc/download?path=${encodeURIComponent(backupPath)}`,
          { headers: { 'x-panel-token': shared.panelToken } },
        );
        assert(downloadResponse.status === 200, `下载备份期望 200，实际 ${downloadResponse.status}`);
        const downloadedBytes = Buffer.from(await downloadResponse.arrayBuffer());
        assert(downloadedBytes.length === backupBytes.length, '下载的备份大小与原文件不一致');

        for (const [label, secretPath] of [
          ['master.key', shared.masterKeyPath],
          ['ai-toolbox.db', shared.databasePath],
        ]) {
          const response = await httpRequest(
            `${shared.baseUrl}/_rpc/download?path=${encodeURIComponent(secretPath)}`,
            { headers: { 'x-panel-token': shared.panelToken } },
          );
          assert(response.status === 403, `下载 ${label} 期望 403，实际 ${response.status}`);
          assert(response.json?.code === 'forbidden', `下载 ${label} 响应码异常: ${response.text.slice(0, 200)}`);
        }
        return `credentials.enc 魔数/magic 校验通过, master.key=32B, 备份=${path.basename(resolvedBackupPath)} 下载200, master.key/db=403`;
      },
    },
    {
      id: '08',
      title: '/_rpc/upload 上传 + exportStagingDir 导出下载 200',
      async run() {
        const capabilities = await rpc('get_runtime_capabilities', {});
        assert(capabilities?.runtimeMode === 'server', `runtimeMode 期望 server，实际 ${capabilities?.runtimeMode}`);
        assert(capabilities?.defaultHideLocalCliTabs === true, 'defaultHideLocalCliTabs 应为 true');
        assert(
          typeof capabilities?.exportStagingDir === 'string' &&
            capabilities.exportStagingDir.length > 0,
          'exportStagingDir 未返回',
        );
        const expectedExports = path.resolve(dataDir, 'tmp', 'exports');
        assert(
          path.resolve(capabilities.exportStagingDir).toLowerCase() === expectedExports.toLowerCase(),
          `exportStagingDir 异常: ${capabilities.exportStagingDir}`,
        );

        const uploadContent = `ai-toolbox upload e2e ${randomHex(4)}`;
        const formData = new FormData();
        formData.append('file', new Blob([uploadContent], { type: 'text/plain' }), 'e2e-upload.txt');
        const uploadResponse = await fetch(`${shared.baseUrl}/_rpc/upload`, {
          method: 'POST',
          headers: { 'x-panel-token': shared.panelToken },
          body: formData,
        });
        const uploadText = await uploadResponse.text();
        let uploadJson = null;
        try {
          uploadJson = JSON.parse(uploadText);
        } catch {
          uploadJson = null;
        }
        assert(
          uploadResponse.status === 200 && uploadJson?.ok === true && typeof uploadJson.path === 'string',
          `上传失败: HTTP ${uploadResponse.status} ${uploadText.slice(0, 200)}`,
        );
        assert(
          path.resolve(uploadJson.path).toLowerCase().startsWith(
            path.resolve(dataDir, 'tmp', 'uploads').toLowerCase() + path.sep,
          ),
          `上传文件未落在 tmp/uploads: ${uploadJson.path}`,
        );
        assert(fs.readFileSync(uploadJson.path, 'utf8') === uploadContent, '上传文件内容不一致');
        const uploadDownload = await httpRequest(
          `${shared.baseUrl}/_rpc/download?path=${encodeURIComponent(uploadJson.path)}`,
          { headers: { 'x-panel-token': shared.panelToken } },
        );
        assert(uploadDownload.status === 200, `下载上传文件期望 200，实际 ${uploadDownload.status}`);
        assert(uploadDownload.text === uploadContent, '下载上传文件内容不一致');

        const exportFileName = `ai-toolbox-export-e2e-${Date.now()}.json`;
        const exportContent = JSON.stringify({ ok: true, marker: randomHex(4) });
        const exportPath = path.join(capabilities.exportStagingDir, exportFileName);
        fs.writeFileSync(exportPath, exportContent, 'utf8');
        const exportDownload = await httpRequest(
          `${shared.baseUrl}/_rpc/download?path=${encodeURIComponent(exportPath)}`,
          { headers: { 'x-panel-token': shared.panelToken } },
        );
        assert(exportDownload.status === 200, `下载 exportStagingDir 导出文件期望 200，实际 ${exportDownload.status}`);
        assert(exportDownload.text === exportContent, '下载导出文件内容不一致');
        return `upload=${uploadJson.name} 下载200, exportStagingDir 导出下载200`;
      },
    },
    {
      id: '09',
      title: '浏览器真实 EventSource 收到后端事件 + 远程 OAuth 粘贴回放 200 + 全程 console.error=0',
      async run() {
        assert(shared.chrome, '浏览器未启动');
        const cdp = shared.chrome.cdp;
        await cdp.evaluate(`(() => {
          window.__e2eSse = { open: false, events: [], errors: [] };
          try {
            const source = new EventSource('/_rpc/events', { withCredentials: true });
            window.__e2eEventSource = source;
            source.onopen = () => { window.__e2eSse.open = true; };
            source.addEventListener('plugins-api-keys-changed', (event) => {
              window.__e2eSse.events.push({ name: 'plugins-api-keys-changed', data: event.data });
            });
            source.onerror = () => { window.__e2eSse.errors.push('error'); };
          } catch (error) {
            window.__e2eSse.errors.push(String(error));
          }
          return true;
        })()`);
        await waitFor(
          async () => {
            const state = await cdp.evaluateJson(`({
              open: Boolean(window.__e2eSse?.open),
              errors: window.__e2eSse?.errors ?? [],
            })`);
            if (state.errors.length > 0) {
              throw new Error(`EventSource 错误: ${JSON.stringify(state.errors)}`);
            }
            return state.open;
          },
          { timeoutMs: 15000, label: 'EventSource /_rpc/events 建立连接' },
        );
        await rpc('plugins_create_api_key', {
          input: { name: `e2e-sse-trigger-${randomHex(2)}`, enabled: true },
        });
        const receivedEvent = await waitFor(
          async () => {
            const state = await cdp.evaluateJson(`({
              events: window.__e2eSse?.events ?? [],
            })`);
            return state.events.length > 0 ? state.events[0] : null;
          },
          { timeoutMs: 15000, label: '浏览器 EventSource 收到后端事件' },
        );
        assert(receivedEvent.name === 'plugins-api-keys-changed', '收到的事件名不匹配');
        let eventPayload = null;
        try {
          eventPayload = JSON.parse(receivedEvent.data);
        } catch {
          eventPayload = null;
        }
        assert(eventPayload && typeof eventPayload === 'object', 'SSE 事件 payload 不是 JSON');
        await cdp.evaluate(`(() => { try { window.__e2eEventSource?.close(); } catch {} return true; })()`);

        shared.oauth = await startOAuthCallbackServer();
        const stateToken = `e2e-state-${randomHex(4)}`;
        const callbackUrl = `http://127.0.0.1:${shared.oauth.port}/auth/callback?code=e2e-code&state=${stateToken}`;
        const oauthResponse = await httpRequest(`${shared.baseUrl}/api/oauth/complete-url`, {
          method: 'POST',
          headers: {
            'Content-Type': 'application/json',
            'x-panel-token': shared.panelToken,
          },
          body: JSON.stringify({ callbackUrl }),
        });
        assert(
          oauthResponse.status === 200 && oauthResponse.json?.ok === true,
          `OAuth 回调回放失败: HTTP ${oauthResponse.status} ${oauthResponse.text.slice(0, 200)}`,
        );
        assert(
          shared.oauth.received.length === 1 &&
            shared.oauth.received[0].method === 'GET' &&
            shared.oauth.received[0].url === `/auth/callback?code=e2e-code&state=${stateToken}`,
          `本地 OAuth 回调服务未收到预期请求: ${JSON.stringify(shared.oauth.received)}`,
        );

        const runtimeErrors = await cdp.evaluateJson(`({
          errors: Array.isArray(window.__e2eRuntimeErrors) ? window.__e2eRuntimeErrors : [],
        })`);
        const consoleErrorCount = shared.chrome.consoleErrors.length;
        const exceptionCount = shared.chrome.exceptions.length;
        const runtimeErrorCount = runtimeErrors.errors.length;
        if (consoleErrorCount > 0 || exceptionCount > 0 || runtimeErrorCount > 0) {
          const details = [
            ...shared.chrome.consoleErrors.slice(0, 5).map((text) => `console.error: ${text}`),
            ...shared.chrome.exceptions.slice(0, 5).map((text) => `exception: ${text}`),
            ...runtimeErrors.errors.slice(0, 5).map((text) => `runtime: ${text}`),
          ].join(' | ');
          throw new Error(
            `浏览器 console.error=${consoleErrorCount}, 未捕获异常=${exceptionCount}, runtimeError=${runtimeErrorCount}: ${details}`,
          );
        }
        return `EventSource 收到 ${receivedEvent.name}, OAuth 回放200, console.error=0, exceptions=0`;
      },
    },
    {
      id: '09a',
      title: '单端口直接访问 & 刷新 /mcp：HTTP 200 text/html、渲染 MCP 管理页、404=0/console.error=0/exceptions=0',
      async run() {
        assert(shared.chrome, '浏览器未启动');
        const cdp = shared.chrome.cdp;
        const mcpUrl = `${shared.baseUrl}/mcp`;
        const documentResponsesForMcp = () =>
          shared.chrome.networkResponses.filter(
            (entry) => entry.type === 'Document' && entry.url === mcpUrl,
          );
        const readLoadToken = () =>
          cdp.evaluate('window.__e2eLoadToken ?? null').catch(() => null);
        const waitForMcpPage = async (previousToken, expectedResponseCount) =>
          waitFor(
            async () => {
              const responses = documentResponsesForMcp();
              if (responses.length < expectedResponseCount) return null;
              const token = await readLoadToken();
              if (!token || token === previousToken) return null;
              const state = await cdp
                .evaluateJson(`(() => {
                  const heading = document.querySelector('h1');
                  const inputPlaceholders = [...document.querySelectorAll('input')].map(
                    (input) => input.getAttribute('placeholder') || '',
                  );
                  const buttonTexts = [...document.querySelectorAll('button')].map(
                    (button) => (button.innerText || '').trim(),
                  );
                  return {
                    ready: document.readyState,
                    path: location.pathname,
                    heading: heading ? heading.innerText.trim() : '',
                    searchPlaceholder: inputPlaceholders.find((text) =>
                      /Search name|搜索名称/.test(text),
                    ) || '',
                    addServerButton: buttonTexts.some((text) =>
                      /^(Add Server|添加服务器)$/.test(text),
                    ),
                    rootLength: document.getElementById('root')
                      ? document.getElementById('root').innerHTML.length
                      : 0,
                  };
                })()`)
                .catch(() => null);
              if (!state || state.ready === 'loading') return null;
              if (state.path !== '/mcp') return null;
              if (!state.heading.includes('MCP')) return null;
              if (!state.searchPlaceholder) return null;
              if (!state.addServerButton) return null;
              return { state, response: responses[responses.length - 1] };
            },
            { timeoutMs: 30000, intervalMs: 300, label: 'MCP 管理页渲染完成' },
          );
        const assertMcpHtmlResponse = (label, response) => {
          assert(
            response.status === 200,
            `${label} GET /mcp 期望 HTTP 200，实际 ${response.status}`,
          );
          const contentType = String(response.contentType || response.mimeType || '').toLowerCase();
          assert(
            contentType.includes('text/html'),
            `${label} GET /mcp Content-Type 期望 text/html，实际 ${contentType || '(empty)'}`,
          );
        };

        const previousToken = await readLoadToken();
        const beforeNavigateCount = documentResponsesForMcp().length;
        await cdp.send('Page.navigate', { url: mcpUrl });
        const firstLoad = await waitForMcpPage(previousToken, beforeNavigateCount + 1);
        assertMcpHtmlResponse('直接访问', firstLoad.response);

        const beforeReloadToken = await readLoadToken();
        assert(
          beforeReloadToken && beforeReloadToken !== previousToken,
          '刷新前未获取到新的文档加载 token',
        );
        const beforeReloadCount = documentResponsesForMcp().length;
        await cdp.send('Page.reload', { ignoreCache: true });
        const secondLoad = await waitForMcpPage(beforeReloadToken, beforeReloadCount + 1);
        assertMcpHtmlResponse('刷新', secondLoad.response);

        assert(
          shared.chrome.notFoundResponses.length === 0,
          `全程出现 404 响应: ${JSON.stringify(shared.chrome.notFoundResponses.slice(0, 5))}`,
        );
        assert(
          shared.chrome.consoleErrors.length === 0,
          `console.error=${shared.chrome.consoleErrors.length}: ${JSON.stringify(shared.chrome.consoleErrors.slice(0, 5))}`,
        );
        assert(
          shared.chrome.exceptions.length === 0,
          `未捕获异常=${shared.chrome.exceptions.length}: ${JSON.stringify(shared.chrome.exceptions.slice(0, 5))}`,
        );
        return `直接访问 HTTP ${firstLoad.response.status} ${firstLoad.response.contentType}; 刷新 HTTP ${secondLoad.response.status}; heading=${secondLoad.state.heading}; 404=0, console.error=0, exceptions=0`;
      },
    },
    {
      id: '09b',
      title: 'Skills Inventory 导出落到 <data_dir>/tmp/exports + /_rpc/download 200 合法 JSON(schema_version=1)',
      async run() {
        const exportPath = await rpc('skills_export_inventory_file', {});
        assert(
          typeof exportPath === 'string' && exportPath.trim().length > 0,
          `skills_export_inventory_file 未返回路径: ${JSON.stringify(exportPath)}`,
        );
        const expectedExportsDir = path.resolve(dataDir, 'tmp', 'exports');
        const resolvedExportPath = path.resolve(exportPath);
        assert(
          resolvedExportPath.toLowerCase().startsWith(
            expectedExportsDir.toLowerCase() + path.sep,
          ),
          `导出路径未落在隔离数据目录 tmp/exports: ${exportPath}`,
        );
        assert(
          /^skill-group-\d+\.json$/.test(path.basename(resolvedExportPath)),
          `导出文件名异常: ${path.basename(resolvedExportPath)}`,
        );
        assert(
          fs.existsSync(resolvedExportPath),
          `导出文件不存在: ${resolvedExportPath}`,
        );

        const download = await httpRequest(
          `${shared.baseUrl}/_rpc/download?path=${encodeURIComponent(exportPath)}`,
          { headers: { 'x-panel-token': shared.panelToken } },
        );
        assert(
          download.status === 200,
          `下载导出的 Inventory 期望 200，实际 ${download.status}: ${download.text.slice(0, 200)}`,
        );
        assert(
          download.json && typeof download.json === 'object',
          `导出的 Inventory 不是合法 JSON: ${download.text.slice(0, 200)}`,
        );
        assert(
          download.json.schema_version === 1,
          `导出的 Inventory schema_version 期望 1，实际 ${JSON.stringify(download.json.schema_version)}`,
        );
        assert(
          Array.isArray(download.json.skills),
          `导出的 Inventory 缺少 skills 数组: ${download.text.slice(0, 200)}`,
        );
        assert(
          Array.isArray(download.json.groups),
          `导出的 Inventory 缺少 groups 数组: ${download.text.slice(0, 200)}`,
        );
        return `export=${resolvedExportPath}, download HTTP 200, schema_version=1, skills=${download.json.skills.length}, groups=${download.json.groups.length}`;
      },
    },
    {
      id: '10',
      title: '分端口模式：面板端口 /v1/* 404，网关端口直连 200',
      async run() {
        if (shared.chrome) {
          await stopChild(shared.chrome.entry);
          shared.chrome.cdp.close();
        }
        await stopChild(shared.server1);
        const panelPort = await findFreePort();
        let gatewayPort = await findFreePort();
        while (gatewayPort === panelPort) {
          gatewayPort = await findFreePort();
        }
        shared.server2 = spawnServer(
          buildServerEnv({
            AI_TOOLBOX_GATEWAY_PORT: String(gatewayPort),
            AI_TOOLBOX_PANEL_PORT: String(panelPort),
          }),
          'server-split',
        );
        const panelBase = `http://127.0.0.1:${panelPort}`;
        const gatewayBase = `http://127.0.0.1:${gatewayPort}`;
        await waitForHttpReady(`${panelBase}/health`, shared.server2, '分端口 server panel');

        const panelV1 = await httpRequest(`${panelBase}/v1/chat/completions`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            model: 'e2e-smart-model',
            messages: [{ role: 'user', content: 'should be 404' }],
          }),
        });
        assert(panelV1.status === 404, `分端口面板端口 /v1/* 期望 404，实际 ${panelV1.status}: ${panelV1.text.slice(0, 200)}`);

        const beforeCount = shared.mock.requests.length;
        const directResponse = await httpRequest(
          `${gatewayBase}/plugin/model-router/v1/chat/completions`,
          {
            method: 'POST',
            headers: {
              'Content-Type': 'application/json',
              Authorization: `Bearer ${shared.globalKey}`,
            },
            body: JSON.stringify({
              model: 'e2e-smart-model',
              messages: [{ role: 'user', content: 'direct gateway split port' }],
            }),
          },
        );
        assert(
          directResponse.status === 200,
          `分端口网关端口直连期望 200，实际 ${directResponse.status}: ${directResponse.text.slice(0, 300)}`,
        );
        assert(Array.isArray(directResponse.json?.choices), '分端口直连响应缺少 choices');
        assert(
          shared.mock.requests.length === beforeCount + 1,
          `分端口直连后上游请求数未增加 (${beforeCount} -> ${shared.mock.requests.length})`,
        );
        return `panel:${panelPort} /v1/*=404; gateway:${gatewayPort} 直连=200`;
      },
    },
  ];

  let abortError = null;
  try {
    for (const step of steps) {
      if (abortError) {
        results.push({
          id: step.id,
          title: step.title,
          ok: false,
          detail: `未执行（前置失败: ${abortError.message}）`,
        });
        continue;
      }
      try {
        console.log(`[STEP] ${step.id} ${step.title}`);
        const detail = await step.run();
        results.push({ id: step.id, title: step.title, ok: true, detail });
        console.log(`[STEP] ${step.id} -> PASS: ${detail}`);
      } catch (error) {
        abortError = error;
        results.push({
          id: step.id,
          title: step.title,
          ok: false,
          detail: error.message,
        });
        console.log(`[STEP] ${step.id} -> FAIL: ${error.message}`);
      }
    }
  } finally {
    // 场景 11：清理所有本脚本 spawn 的子进程与临时目录
    let cleanupOk = true;
    const cleanupDetails = [];
    try {
      if (shared.chrome) {
        shared.chrome.cdp.close();
        await stopChild(shared.chrome.entry);
      }
      for (const serverEntry of [shared.server1, shared.server2]) {
        if (serverEntry && !serverEntry.exited) {
          await stopChild(serverEntry);
        }
      }
      await stopAllTrackedChildren();
      const stillAlive = [...activeChildren.values()].filter((entry) => !entry.exited);
      if (stillAlive.length > 0) {
        cleanupOk = false;
        cleanupDetails.push(
          `仍有未退出子进程: ${stillAlive.map((entry) => `${entry.label}:${entry.child.pid}`).join(',')}`,
        );
      }
      if (shared.mock) {
        try {
          await shared.mock.close();
        } catch {
          // ignore
        }
      }
      if (shared.oauth) {
        try {
          await shared.oauth.close();
        } catch {
          // ignore
        }
      }
      const removed = await removeTempRoot();
      if (!removed) {
        cleanupOk = false;
        cleanupDetails.push(`临时目录未清理干净: ${tempRoot}`);
      }
      cleanupDetails.unshift(
        `子进程 ${activeChildren.size} 个均已退出, 临时目录已删除=${removed}`,
      );
    } catch (error) {
      cleanupOk = false;
      cleanupDetails.push(`清理异常: ${error.message}`);
    }
    results.push({
      id: '11',
      title: 'finally 清理：仅终止本脚本 spawn 的 PID、关闭本地 HTTP 服务、删除临时目录',
      ok: cleanupOk,
      detail: cleanupDetails.join('; '),
    });
  }

  // 若 abortError 发生在场景 10 之前，场景 10 已记录失败，场景 11 也已记录。
  if (results.length < 11) {
    const existingIds = new Set(results.map((result) => result.id));
    for (const step of steps) {
      if (!existingIds.has(step.id)) {
        results.push({
          id: step.id,
          title: step.title,
          ok: false,
          detail: '未执行',
        });
      }
    }
    results.sort((left, right) => left.id.localeCompare(right.id));
  }

  printSummary();
  const failed = results.filter((result) => !result.ok).length;
  process.exit(failed === 0 ? 0 : 1);
}

main().catch(async (error) => {
  console.error(`[verify-docker-e2e] 未捕获失败: ${error?.stack ?? error}`);
  try {
    await stopAllTrackedChildren();
    await removeTempRoot();
  } catch {
    // ignore
  }
  process.exit(1);
});
