#!/usr/bin/env node
// 防线 1：真实桌面版 ai-toolbox.exe 隔离烟测脚本。
//
// 用法：
//   node scripts/verify-desktop-smoke.mjs [--skip-build]
//
// 安全隔离策略（不会干扰本机正在运行的正式版 AI Toolbox）：
// 1. 只把 tauri/target/debug/ai-toolbox.exe 复制到 %TEMP%/aitb-desktop-smoke-* 下，
//    对临时副本内嵌的 Tauri Config 做等长字节补丁，替换 identifier（单实例互斥量/
//    窗口类名）与 deep-link scheme，避免与本机正式版的 com.ai-toolbox / aitoolbox 冲突。
// 2. 启动前先用 headless server 在隔离 data/ 中初始化设置：
//    launch_on_startup=false、minimize_to_tray_on_close=false 等，避免改写注册表 Run 项
//    或启动后隐藏到托盘。
// 3. 通过 AI_TOOLBOX_CLI_BINARY 指向本机已安装的 aitoolbox（若存在）以避免启动时同步覆盖；
//    通过 WEBVIEW2_USER_DATA_FOLDER / AI_TOOLBOX_DATA_DIR / AI_TOOLBOX_CONTROL_FILE 隔离。
// 4. 退出时优雅调用 exit_app，只终止本脚本 spawn 的 PID；清理临时目录、临时 deep-link
//    注册表键和临时配置目录，并校验正式版进程/注册表/已安装 CLI 前后不变。

import { spawn, spawnSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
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

const desktopBinary = path.join(
  projectRoot,
  'tauri',
  'target',
  'debug',
  isWindows ? 'ai-toolbox.exe' : 'ai-toolbox',
);
const serverBinary = path.join(
  projectRoot,
  'tauri',
  'target',
  'debug',
  isWindows ? 'ai-toolbox-server.exe' : 'ai-toolbox-server',
);
const cliBinary = path.join(
  projectRoot,
  'cli',
  'target',
  'debug',
  isWindows ? 'aitoolbox.exe' : 'aitoolbox',
);
const uiDirCandidates = [path.join(projectRoot, 'dist-web'), path.join(projectRoot, 'dist')];

const tempRoot = path.join(
  os.tmpdir(),
  `aitb-desktop-smoke-${Date.now()}-${randomHex(3)}`,
);
const dataDir = path.join(tempRoot, 'data');
const controlFile = path.join(tempRoot, 'control.json');
const seedControlFile = path.join(tempRoot, 'seed-control.json');
const patchedExePath = path.join(tempRoot, isWindows ? 'ai-toolbox-smoke.exe' : 'ai-toolbox-smoke');
const webview2Dir = path.join(tempRoot, 'webview2');
const seedAdminUsername = 'smoke-seed';
const seedAdminPassword = `SmokeSeed!${randomHex(3)}`;

const installedCliPath = isWindows
  ? path.join(process.env.LOCALAPPDATA ?? '', 'AI Toolbox', 'bin', 'aitoolbox.exe')
  : null;

const checks = [];
const activeChildren = new Map();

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
  const missingDesktop = !fs.existsSync(desktopBinary);
  const missingCli = !fs.existsSync(cliBinary);
  const missingServer = !fs.existsSync(serverBinary);
  if (skipBuild && !missingDesktop && !missingCli && !missingServer) {
    return;
  }
  if (missingCli || !skipBuild) {
    runBuildCommand('构建 aitoolbox CLI', 'cargo', ['build', '--manifest-path', 'cli/Cargo.toml']);
  }
  if (missingDesktop || !skipBuild) {
    runBuildCommand('构建桌面版 ai-toolbox（内嵌前端资源）', 'cargo', [
      'build',
      '--manifest-path',
      'tauri/Cargo.toml',
      '--features',
      'tauri/custom-protocol',
    ]);
  }
  if (missingServer || !skipBuild) {
    runBuildCommand('构建 ai-toolbox-server（用于隔离预置设置）', 'cargo', [
      'build',
      '--manifest-path',
      'tauri/Cargo.toml',
      '-p',
      'ai-toolbox-server',
    ]);
  }
  if (!fs.existsSync(desktopBinary)) fail(`未找到桌面可执行文件: ${desktopBinary}`);
  if (!fs.existsSync(cliBinary)) fail(`未找到 CLI 可执行文件: ${cliBinary}`);
  if (!fs.existsSync(serverBinary)) fail(`未找到 server 可执行文件: ${serverBinary}`);
}

function checkDesktopBinaryEmbeddedAssets() {
  const buffer = fs.readFileSync(desktopBinary);
  const text = buffer.toString('latin1');
  const matches = [...new Set(text.match(/assets\/index-[A-Za-z0-9_-]{4,}/g) ?? [])];
  if (matches.length === 0) {
    fail(
      '桌面版 ai-toolbox.exe 未内嵌前端资源（可能缺少 --features tauri/custom-protocol，会尝试访问 http://127.0.0.1:5173）。请不带 --skip-build 重新运行以构建。',
    );
  }
  return matches;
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

function queryRegistry(keyPath, valueName = null) {
  if (!isWindows) return { exists: false, text: '' };
  const args = ['query', keyPath];
  if (valueName) args.push('/v', valueName);
  const result = spawnSync('reg.exe', args, {
    encoding: 'utf8',
    windowsHide: true,
    timeout: 10000,
  });
  return {
    exists: result.status === 0,
    text: (result.stdout ?? '').trim().replace(/\s+/g, ' '),
  };
}

function deleteRegistryKey(keyPath) {
  if (!isWindows) return true;
  spawnSync('reg.exe', ['delete', keyPath, '/f'], {
    stdio: 'ignore',
    windowsHide: true,
    timeout: 10000,
  });
  return !queryRegistry(keyPath).exists;
}

function listAiToolboxProcesses() {
  if (!isWindows) return [];
  const script =
    "$items = @(Get-CimInstance Win32_Process -Filter \"Name='ai-toolbox.exe'\" -ErrorAction SilentlyContinue | ForEach-Object { @{ pid = [int]$_.ProcessId; exe = [string]$_.ExecutablePath } }); ConvertTo-Json -InputObject $items -Compress";
  const result = spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script], {
    encoding: 'utf8',
    windowsHide: true,
    timeout: 15000,
  });
  if (result.status !== 0) return [];
  const trimmed = (result.stdout ?? '').trim();
  if (!trimmed) return [];
  try {
    const parsed = JSON.parse(trimmed);
    const list = Array.isArray(parsed) ? parsed : [parsed];
    return list
      .filter((item) => item && typeof item.pid === 'number')
      .map((item) => ({ pid: item.pid, exe: String(item.exe ?? '') }));
  } catch {
    return [];
  }
}

function queryProcessWindow(pid) {
  if (!isWindows) return null;
  const script = `$p = Get-Process -Id ${pid} -ErrorAction SilentlyContinue; if ($null -ne $p) { [pscustomobject]@{ title = [string]$p.MainWindowTitle; handle = [int64]$p.MainWindowHandle.ToInt64() } | ConvertTo-Json -Compress }`;
  const result = spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script], {
    encoding: 'utf8',
    windowsHide: true,
    timeout: 10000,
  });
  const trimmed = (result.stdout ?? '').trim();
  if (!trimmed) return null;
  try {
    const parsed = JSON.parse(trimmed);
    return { title: String(parsed.title ?? ''), handle: Number(parsed.handle ?? 0) };
  } catch {
    return null;
  }
}

function fingerprintFile(filePath) {
  if (!filePath || !fs.existsSync(filePath)) return null;
  const stats = fs.statSync(filePath);
  return {
    size: stats.size,
    sha256: crypto.createHash('sha256').update(fs.readFileSync(filePath)).digest('hex'),
  };
}

function captureSafetySnapshot() {
  return {
    runKey: queryRegistry(
      'HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run',
      'AI Toolbox',
    ),
    prodScheme: queryRegistry('HKCU\\Software\\Classes\\aitoolbox'),
    installedCli: fingerprintFile(installedCliPath),
    processes: listAiToolboxProcesses(),
  };
}

function buildDesktopBaseEnv() {
  const dirs = {
    home: path.join(tempRoot, 'home'),
    tmp: path.join(tempRoot, 'tmp'),
    codexHome: path.join(tempRoot, 'codex-home'),
  };
  for (const dir of Object.values(dirs)) {
    fs.mkdirSync(dir, { recursive: true });
  }
  return {
    HOME: dirs.home,
    TMP: dirs.tmp,
    TEMP: dirs.tmp,
    CODEX_HOME: dirs.codexHome,
  };
}

function createTrackedChild(child, label) {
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
  entry.exited = true;
}

function readLogTail(logPath, maxChars = 1200) {
  try {
    return fs.readFileSync(logPath, 'utf8').slice(-maxChars).replace(/\s+/g, ' ').trim();
  } catch {
    return '';
  }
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
  throw new Error(`等待超时: ${label}${lastError ? ` (最后错误: ${lastError.message})` : ''}`);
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
    if (this.closed) return Promise.reject(new Error('CDP 连接已关闭'));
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

function patchDesktopBinary(sourcePath, destinationPath, newIdentifier, newScheme) {
  const oldIdentifier = 'com.ai-toolbox';
  const oldScheme = 'aitoolbox';
  assert(newIdentifier.length === oldIdentifier.length, '补丁 identifier 长度必须一致');
  assert(newScheme.length === oldScheme.length, '补丁 scheme 长度必须一致');
  assert(newIdentifier !== oldIdentifier, '补丁 identifier 不能与原值相同');
  assert(newScheme !== oldScheme, '补丁 scheme 不能与原值相同');

  fs.copyFileSync(sourcePath, destinationPath);
  const buffer = fs.readFileSync(destinationPath);
  const marker = Buffer.from('deep-linkdesktopschemesaitoolbox', 'latin1');
  const markerIndex = buffer.indexOf(marker);
  assert(markerIndex >= 0, '未在桌面 exe 中找到内嵌 deep-link 配置标记');
  assert(
    buffer.indexOf(marker, markerIndex + 1) === -1,
    '桌面 exe 中存在多个 deep-link 配置标记，拒绝补丁',
  );
  const schemeStart = markerIndex + Buffer.byteLength('deep-linkdesktopschemes', 'latin1');
  assert(
    buffer.subarray(schemeStart, schemeStart + oldScheme.length).toString('latin1') === oldScheme,
    'deep-link scheme 字节位置校验失败',
  );
  const identifierStart = buffer.lastIndexOf(Buffer.from(oldIdentifier, 'latin1'), markerIndex);
  assert(identifierStart >= 0, '未在桌面 exe 中找到内嵌 identifier');
  assert(
    markerIndex - identifierStart <= 1024,
    `identifier 与 deep-link 配置距离过远 (${markerIndex - identifierStart})，拒绝补丁`,
  );
  buffer.write(newIdentifier, identifierStart, oldIdentifier.length, 'latin1');
  buffer.write(newScheme, schemeStart, oldScheme.length, 'latin1');
  fs.writeFileSync(destinationPath, buffer);

  const patched = fs.readFileSync(destinationPath);
  assert(
    patched.subarray(identifierStart, identifierStart + newIdentifier.length).toString('latin1') ===
      newIdentifier,
    'identifier 补丁写入校验失败',
  );
  assert(
    patched.subarray(schemeStart, schemeStart + newScheme.length).toString('latin1') === newScheme,
    'scheme 补丁写入校验失败',
  );
  return { identifierOffset: identifierStart, schemeOffset: schemeStart };
}

function preseedIsolatedDatabase() {
  fs.mkdirSync(dataDir, { recursive: true });
  const database = new DatabaseSync(path.join(dataDir, 'ai-toolbox.db'));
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

async function seedDesktopSettings(uiDir) {
  preseedIsolatedDatabase();
  const port = await findFreePort();
  const logPath = path.join(tempRoot, 'seed-server.log');
  const logFd = fs.openSync(logPath, 'a');
  const envDirs = {
    home: path.join(tempRoot, 'home'),
    appdata: path.join(tempRoot, 'appdata'),
    localappdata: path.join(tempRoot, 'localappdata'),
    tmp: path.join(tempRoot, 'tmp'),
    codexHome: path.join(tempRoot, 'codex-home'),
  };
  for (const dir of Object.values(envDirs)) fs.mkdirSync(dir, { recursive: true });
  const seedEnv = {
    ...process.env,
    HOME: envDirs.home,
    APPDATA: envDirs.appdata,
    LOCALAPPDATA: envDirs.localappdata,
    TEMP: envDirs.tmp,
    TMP: envDirs.tmp,
    CODEX_HOME: envDirs.codexHome,
    AI_TOOLBOX_DATA_DIR: dataDir,
    AI_TOOLBOX_CONTROL_FILE: seedControlFile,
    AI_TOOLBOX_HOST: '127.0.0.1',
    AI_TOOLBOX_GATEWAY_PORT: String(port),
    AI_TOOLBOX_UI_DIR: uiDir,
    AI_TOOLBOX_TRUSTED_PROXIES: '127.0.0.1/32',
    AI_TOOLBOX_PUBLIC_URL: 'https://seed.invalid',
    AI_TOOLBOX_IS_DOCKER: '1',
  };
  const child = spawn(serverBinary, ['serve'], {
    cwd: projectRoot,
    env: seedEnv,
    stdio: ['ignore', logFd, logFd],
    windowsHide: true,
  });
  const entry = createTrackedChild(child, 'seed-server');
  entry.logPath = logPath;
  const baseUrl = `http://127.0.0.1:${port}`;
  try {
    await waitFor(
      async () => {
        if (entry.exited) {
          fail(`预置 server 提前退出 (${JSON.stringify(entry.exitInfo)}): ${readLogTail(logPath)}`);
        }
        const response = await fetch(`${baseUrl}/health`, { signal: AbortSignal.timeout(1500) });
        return response.status === 200;
      },
      { timeoutMs: 60000, intervalMs: 300, label: '预置 server /health' },
    );
    const setup = await httpRequest(`${baseUrl}/api/panel/setup`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ username: seedAdminUsername, password: seedAdminPassword }),
    });
    assert(
      setup.status === 200 && setup.json?.ok === true && typeof setup.json.token === 'string',
      `预置 server 初始化管理员失败: HTTP ${setup.status} ${setup.text.slice(0, 200)}`,
    );
    const panelToken = setup.json.token;
    const rpc = async (command, args) => {
      const response = await httpRequest(`${baseUrl}/_rpc/invoke/${command}`, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          'x-panel-token': panelToken,
        },
        body: JSON.stringify(args),
      });
      assert(
        response.status === 200 && response.json?.ok === true,
        `预置 RPC ${command} 失败: HTTP ${response.status} ${response.text.slice(0, 300)}`,
      );
      return response.json.data;
    };
    const settings = await rpc('get_settings', {});
    assert(settings && typeof settings === 'object', 'get_settings 未返回对象');
    settings.launch_on_startup = false;
    settings.minimize_to_tray_on_close = false;
    settings.start_minimized = false;
    settings.start_lightweight = false;
    settings.lightweight_on_close = false;
    settings.keep_computer_awake = false;
    settings.auto_check_update = false;
    settings.language = 'en-US';
    await rpc('save_settings', { settings });
    const verified = await rpc('get_settings', {});
    assert(verified?.launch_on_startup === false, '预置 launch_on_startup=false 未生效');
    assert(
      verified?.minimize_to_tray_on_close === false,
      '预置 minimize_to_tray_on_close=false 未生效',
    );
    assert(verified?.language === 'en-US', '预置 language=en-US 未生效');
    return { settingsVerified: true };
  } finally {
    await stopChild(entry);
    try {
      fs.closeSync(logFd);
    } catch {
      // ignore
    }
    try {
      if (fs.existsSync(seedControlFile)) fs.rmSync(seedControlFile, { force: true });
    } catch {
      // ignore
    }
  }
}

async function readDesktopSnapshot(cdp) {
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
      href: location.href,
      documentTitle: document.title,
      ready: document.readyState,
      rootLength: document.getElementById('root')
        ? document.getElementById('root').innerHTML.length
        : 0,
      mainLength: document.querySelector('main')
        ? document.querySelector('main').innerText.trim().length
        : 0,
      toolbarItems,
      tabs,
      bodyText: bodyText.slice(0, 1800),
      hasPasswordInput: Boolean(document.querySelector('input[type="password"]')),
      loginPageMarkers: /Create admin account|Sign in to panel|初始化管理员账号|登录管理面板/.test(bodyText),
      errorBoundary: /Something went wrong|出错了|页面发生错误|ErrorBoundary/i.test(bodyText),
    };
  })()`);
}

async function waitForDesktopUi(cdp) {
  let lastSnapshot = null;
  const deadline = Date.now() + 60000;
  while (Date.now() < deadline) {
    try {
      lastSnapshot = await readDesktopSnapshot(cdp);
      const hasSsh = lastSnapshot.toolbarItems.some((item) => /SSH/i.test(item));
      if (
        lastSnapshot.ready === 'complete' &&
        lastSnapshot.rootLength > 200 &&
        lastSnapshot.tabs.length >= 10 &&
        hasSsh
      ) {
        return lastSnapshot;
      }
    } catch {
      // 页面加载期间 evaluate 可能短暂失败
    }
    await sleep(300);
  }
  throw new Error(
    `桌面 WebView2 页面未就绪: path=${lastSnapshot?.path} rootLength=${lastSnapshot?.rootLength} tabs=${lastSnapshot?.tabs?.length ?? 0} toolbar=${JSON.stringify(lastSnapshot?.toolbarItems ?? [])}`,
  );
}

async function waitForRoute(cdp, label, pathPrefix) {
  let lastSnapshot = null;
  const deadline = Date.now() + 20000;
  while (Date.now() < deadline) {
    try {
      lastSnapshot = await readDesktopSnapshot(cdp);
      if (lastSnapshot.path.startsWith(pathPrefix) && lastSnapshot.mainLength > 15) {
        await sleep(350);
        lastSnapshot = await readDesktopSnapshot(cdp);
        if (lastSnapshot.path.startsWith(pathPrefix) && lastSnapshot.mainLength > 15) {
          return lastSnapshot;
        }
      }
    } catch {
      // ignore transient evaluate errors
    }
    await sleep(250);
  }
  throw new Error(
    `切换到 ${label} 后未正常渲染: 期望路径前缀 ${pathPrefix}, 实际 path=${lastSnapshot?.path} mainLength=${lastSnapshot?.mainLength}`,
  );
}

function printSummary() {
  console.log('\n================ Desktop Smoke Summary ================');
  for (const check of checks) {
    const status = check.ok ? 'PASS' : 'FAIL';
    const detail = check.detail ? `  — ${check.detail}` : '';
    console.log(`[${status}] ${check.label}${detail}`);
  }
  const passed = checks.filter((check) => check.ok).length;
  console.log('------------------------------------------------------');
  console.log(`通过 ${passed}/${checks.length}`);
}

async function main() {
  const preSafety = (() => {
    try {
      ensureBuild();
      return captureSafetySnapshot();
    } catch (error) {
      checks.push({ label: '预检与构建', ok: false, detail: error.message });
      printSummary();
      process.exit(1);
    }
  })();

  let uiDir = null;
  let patchedConfigDir = null;
  let patchedLocalDir = null;
  let patchedIdentity = null;
  let desktopEntry = null;
  let desktopLogPath = null;
  let desktopLogFd = null;
  let cdp = null;
  let patchedScheme = null;
  let patchedIdentifier = null;
  let gracefulExitObserved = false;
  let fatalError = null;
  const consoleErrors = [];
  const exceptions = [];

  const addCheck = async (label, fn) => {
    try {
      const detail = await fn();
      checks.push({ label, ok: true, detail: detail ?? '' });
      console.log(`[CHECK PASS] ${label}${detail ? ` — ${detail}` : ''}`);
      return detail;
    } catch (error) {
      checks.push({ label, ok: false, detail: error.message });
      console.log(`[CHECK FAIL] ${label}: ${error.message}`);
      throw error;
    }
  };

  try {
    fs.mkdirSync(tempRoot, { recursive: true });
    fs.mkdirSync(dataDir, { recursive: true });
    uiDir = findUiDir();
    assert(uiDir, '未找到 Web 前端构建产物 (dist-web 或 dist)');

    const embeddedAssets = checkDesktopBinaryEmbeddedAssets();
    await addCheck('预检：桌面 exe 内嵌前端资源与隔离环境准备', async () => {
      return `frontend assets=${embeddedAssets.join(', ')}, temp=${tempRoot}`;
    });

    const gatewayPort = await findFreePort();
    let cdpPort = await findFreePort();
    while (cdpPort === gatewayPort) {
      cdpPort = await findFreePort();
    }

    // 选择唯一的隔离 identifier 与 scheme，并确保不会覆盖既有注册表项/目录
    const roamingBase = process.env.APPDATA || path.join(os.homedir(), 'AppData', 'Roaming');
    const localBase =
      process.env.LOCALAPPDATA || path.join(os.homedir(), 'AppData', 'Local');
    let identity = null;
    for (let attempt = 0; attempt < 5; attempt += 1) {
      const identifier = `com.ai-${randomHex(4).slice(0, 7)}`;
      const scheme = `aitb${randomHex(3).slice(0, 5)}`;
      const schemeKey = `HKCU\\Software\\Classes\\${scheme}`;
      const configDir = path.join(roamingBase, identifier);
      const localDir = path.join(localBase, identifier);
      if (
        !queryRegistry(schemeKey).exists &&
        !fs.existsSync(configDir) &&
        !fs.existsSync(localDir)
      ) {
        identity = { identifier, scheme, schemeKey, configDir, localDir };
        break;
      }
    }
    assert(identity, '无法生成不冲突的隔离 identifier / deep-link scheme');
    patchedIdentifier = identity.identifier;
    patchedScheme = identity.scheme;
    patchedConfigDir = identity.configDir;
    patchedLocalDir = identity.localDir;

    await addCheck('补丁：生成隔离桌面 exe 副本（替换 identifier / deep-link scheme）', async () => {
      patchedIdentity = patchDesktopBinary(
        desktopBinary,
        patchedExePath,
        patchedIdentifier,
        patchedScheme,
      );
      return `identifier=${patchedIdentifier}, scheme=${patchedScheme}, offsets=${patchedIdentity.identifierOffset}/${patchedIdentity.schemeOffset}`;
    });

    await addCheck('预置：headless server 初始化隔离数据库并关闭开机自启/托盘最小化', async () => {
      const result = await seedDesktopSettings(uiDir);
      assert(fs.existsSync(path.join(dataDir, 'ai-toolbox.db')), '预置数据库未生成');
      return `settingsVerified=${result.settingsVerified}, launch_on_startup=false, minimize_to_tray_on_close=false`;
    });

    const desktopEnv = {
      ...process.env,
      ...buildDesktopBaseEnv(),
      AI_TOOLBOX_DATA_DIR: dataDir,
      AI_TOOLBOX_GATEWAY_PORT: String(gatewayPort),
      AI_TOOLBOX_CONTROL_FILE: controlFile,
      AI_TOOLBOX_WINDOW_TITLE: 'AI Toolbox Desktop Smoke',
      AI_TOOLBOX_CLI_BINARY: installedCliPath && fs.existsSync(installedCliPath) ? installedCliPath : cliBinary,
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${cdpPort}`,
      WEBVIEW2_USER_DATA_FOLDER: webview2Dir,
    };
    fs.mkdirSync(webview2Dir, { recursive: true });
    desktopLogPath = path.join(tempRoot, 'desktop.log');
    desktopLogFd = fs.openSync(desktopLogPath, 'a');

    await addCheck('启动：真实桌面进程 + 隔离 control.json + WebView2 远程调试端口', async () => {
      const child = spawn(patchedExePath, [], {
        cwd: tempRoot,
        env: desktopEnv,
        stdio: ['ignore', desktopLogFd, desktopLogFd],
      });
      desktopEntry = createTrackedChild(child, 'ai-toolbox-desktop');
      const control = await waitFor(
        async () => {
          if (desktopEntry.exited) {
            fail(
              `桌面进程提前退出 (${JSON.stringify(desktopEntry.exitInfo)}): ${readLogTail(desktopLogPath)}`,
            );
          }
          if (!fs.existsSync(controlFile)) return null;
          try {
            const parsed = JSON.parse(fs.readFileSync(controlFile, 'utf8'));
            if (!parsed || !parsed.pid) return null;
            return parsed;
          } catch {
            return null;
          }
        },
        { timeoutMs: 120000, intervalMs: 400, label: '隔离 control.json 生成' },
      );
      assert(
        control.pid === child.pid,
        `control.json pid=${control.pid} 与脚本 spawn 的 pid=${child.pid} 不一致`,
      );
      assert(
        path.resolve(String(control.dataDir ?? '')).toLowerCase() ===
          path.resolve(dataDir).toLowerCase(),
        `control.json dataDir 未指向隔离目录: ${control.dataDir}`,
      );
      return `pid=${child.pid}, controlUrl=${control.url}, dataDir 隔离一致`;
    });

    await addCheck('窗口：断言真实桌面窗口打开且加载内嵌前端（非 Web 登录页）', async () => {
      const windowInfo = await waitFor(
        async () => {
          if (desktopEntry.exited) {
            fail(
              `桌面进程提前退出 (${JSON.stringify(desktopEntry.exitInfo)}): ${readLogTail(desktopLogPath)}`,
            );
          }
          const info = queryProcessWindow(desktopEntry.child.pid);
          if (info && info.handle !== 0 && info.title.includes('AI Toolbox Desktop Smoke')) {
            return info;
          }
          return null;
        },
        { timeoutMs: 40000, intervalMs: 500, label: '桌面主窗口句柄与标题' },
      );

      const target = await waitFor(
        async () => {
          if (desktopEntry.exited) {
            fail(`桌面进程提前退出: ${readLogTail(desktopLogPath)}`);
          }
          try {
            const response = await fetch(`http://127.0.0.1:${cdpPort}/json/list`, {
              signal: AbortSignal.timeout(1200),
            });
            if (!response.ok) return null;
            const list = await response.json();
            const pageTarget = list.find(
              (item) =>
                item.type === 'page' &&
                typeof item.webSocketDebuggerUrl === 'string' &&
                item.url &&
                item.url !== 'about:blank',
            );
            return pageTarget ?? null;
          } catch {
            return null;
          }
        },
        { timeoutMs: 60000, intervalMs: 300, label: 'WebView2 CDP 页面目标' },
      );
      assert(
        /^(https?:\/\/tauri\.localhost|tauri:\/\/localhost)/i.test(target.url),
        `WebView2 页面 URL 异常（可能未内嵌前端而加载了 devUrl）: ${target.url}`,
      );

      cdp = await CdpConnection.connect(target.webSocketDebuggerUrl);
      cdp.on('Runtime.consoleAPICalled', (params) => {
        if (params.type !== 'error') return;
        const text = (params.args ?? [])
          .map((arg) =>
            arg.value !== undefined ? String(arg.value) : arg.description ?? arg.type ?? '',
          )
          .join(' ');
        consoleErrors.push(text);
      });
      cdp.on('Runtime.exceptionThrown', (params) => {
        const details = params.exceptionDetails ?? {};
        exceptions.push(details.exception?.description ?? details.text ?? 'unknown exception');
      });
      await cdp.send('Page.enable');
      await cdp.send('Runtime.enable');
      await cdp.evaluate(`(() => {
        if (!window.__smokeRuntimeErrors) {
          window.__smokeRuntimeErrors = [];
          window.addEventListener('error', (event) => {
            window.__smokeRuntimeErrors.push(String(event.message || event.error));
          });
          window.addEventListener('unhandledrejection', (event) => {
            window.__smokeRuntimeErrors.push('unhandledrejection: ' + String(event.reason));
          });
        }
        return true;
      })()`);
      return `windowTitle="${windowInfo.title}", hwnd=${windowInfo.handle}, url=${target.url}`;
    });

    let initialSnapshot = null;
    await addCheck('界面：桌面顶栏默认完整显示 CLI Tabs（≥10）与右侧工具栏', async () => {
      initialSnapshot = await waitForDesktopUi(cdp);
      assert(
        !initialSnapshot.loginPageMarkers && !initialSnapshot.hasPasswordInput,
        `出现 Web 登录/初始化页标记: ${initialSnapshot.bodyText.slice(0, 160)}`,
      );
      assert(initialSnapshot.rootLength > 200, '桌面页面根节点为空');
      assert(initialSnapshot.tabs.length >= 10, `桌面 CLI Tab 数量不足: ${initialSnapshot.tabs.length}`);
      const hasItem = (pattern) => initialSnapshot.toolbarItems.some((item) => pattern.test(item));
      for (const [name, pattern] of [
        ['SSH', /SSH/i],
        ['WSL', /WSL/i],
        ['Skills', /Skills/i],
        ['MCP', /MCP/i],
        ['Gateway/网关', /Gateway|网关/i],
        ['Plugins/插件', /Plugins|插件/i],
        ['Image/生图', /Image|生图/i],
      ]) {
        assert(
          hasItem(pattern),
          `右侧工具栏缺少 ${name}: ${JSON.stringify(initialSnapshot.toolbarItems)}`,
        );
      }
      return `CLI tabs=${initialSnapshot.tabs.length}, toolbar=${JSON.stringify(initialSnapshot.toolbarItems)}`;
    });

    await addCheck('运行时：runtimeMode=desktop, supportsTray=true, defaultHideLocalCliTabs=false', async () => {
      const rawCapabilities = await cdp.evaluate(
        `window.__TAURI_INTERNALS__.invoke('get_runtime_capabilities', {})`,
        { timeoutMs: 15000 },
      );
      const capabilities =
        typeof rawCapabilities === 'string' ? JSON.parse(rawCapabilities) : rawCapabilities;
      assert(capabilities && typeof capabilities === 'object', 'get_runtime_capabilities 返回为空');
      assert(
        capabilities.runtimeMode === 'desktop',
        `runtimeMode 期望 desktop，实际 ${JSON.stringify(capabilities.runtimeMode)}`,
      );
      assert(
        capabilities.supportsTray === true,
        `supportsTray 期望 true，实际 ${JSON.stringify(capabilities.supportsTray)}`,
      );
      assert(
        capabilities.defaultHideLocalCliTabs === false,
        `defaultHideLocalCliTabs 期望 false，实际 ${JSON.stringify(capabilities.defaultHideLocalCliTabs)}`,
      );
      if (isWindows) {
        assert(capabilities.supportsWsl === true, 'Windows 桌面态 supportsWsl 应为 true');
      }
      return `runtimeMode=${capabilities.runtimeMode}, supportsTray=${capabilities.supportsTray}, defaultHideLocalCliTabs=${capabilities.defaultHideLocalCliTabs}, supportsWsl=${capabilities.supportsWsl}`;
    });

    await addCheck('切换：依次点击 Codex / Claude Code / Gateway / Plugins / Skills / MCP / Settings', async () => {
      const routeResults = [];

      const clickTab = async (label, patternSource) => {
        const result = await cdp.evaluateJson(`(() => {
          const tabs = [...document.querySelectorAll('.ant-tabs-tab')];
          const target = tabs.find((element) => ${patternSource}.test(element.innerText.trim()));
          if (!target) return { ok: false, available: tabs.map((element) => element.innerText.trim()) };
          const button = target.querySelector('.ant-tabs-tab-btn') || target;
          button.click();
          return { ok: true, text: target.innerText.trim() };
        })()`);
        assert(result?.ok, `未找到 Tab ${label}: ${JSON.stringify(result?.available ?? [])}`);
        return result.text;
      };

      const clickToolbar = async (label, patternSource) => {
        const result = await cdp.evaluateJson(`(() => {
          const actions = document.querySelector('header [class*="actionsArea"]');
          if (!actions) return { ok: false, reason: '未找到右侧工具栏' };
          if (${patternSource} === 'settings') {
            const settings = actions.querySelector('[class*="settingsBtn"]');
            if (!settings) return { ok: false, reason: '未找到 Settings 按钮' };
            settings.click();
            return { ok: true, text: settings.innerText.trim() };
          }
          const spans = [...actions.querySelectorAll('span')];
          const target = spans.find((element) => ${patternSource}.test(element.innerText.trim()));
          if (!target) {
            return {
              ok: false,
              available: [...actions.querySelectorAll('span')].map((element) => element.innerText.trim()),
            };
          }
          target.click();
          return { ok: true, text: target.innerText.trim() };
        })()`);
        assert(result?.ok, `未找到工具栏按钮 ${label}: ${JSON.stringify(result?.available ?? result?.reason)}`);
        return result.text;
      };

      const navigationPlan = [
        {
          name: 'Codex',
          pathPrefix: '/coding/codex',
          click: () => clickTab('Codex', '/^Codex$/i'),
        },
        {
          name: 'Claude Code',
          pathPrefix: '/coding/claudecode',
          click: () => clickTab('Claude Code', '/^Claude\\s*Code$/i'),
        },
        {
          name: 'Gateway',
          pathPrefix: '/gateway',
          click: () => clickToolbar('Gateway', '/^(Gateway|网关)$/i'),
        },
        {
          name: 'Plugins',
          pathPrefix: '/plugins',
          click: () => clickToolbar('Plugins', '/^(Plugins|插件)$/i'),
        },
        {
          name: 'Skills',
          pathPrefix: '/skills',
          click: () => clickToolbar('Skills', '/^Skills$/i'),
        },
        {
          name: 'MCP',
          pathPrefix: '/mcp',
          click: () => clickToolbar('MCP', '/^MCP$/i'),
        },
        {
          name: 'Settings',
          pathPrefix: '/settings',
          click: () => clickToolbar('Settings', '"settings"'),
        },
      ];

      for (const plan of navigationPlan) {
        await plan.click();
        const snapshot = await waitForRoute(cdp, plan.name, plan.pathPrefix);
        assert(!snapshot.errorBoundary, `${plan.name} 页面出现错误边界: ${snapshot.bodyText.slice(0, 160)}`);
        routeResults.push(`${plan.name}:${snapshot.path}(main=${snapshot.mainLength})`);
      }
      return routeResults.join(', ');
    });

    await addCheck('控制台：console.error=0 且未捕获异常=0', async () => {
      // 在检查前给页面事件循环一点时间吐出异步错误
      await sleep(500);
      const runtimeErrors = await cdp.evaluateJson(`({
        errors: Array.isArray(window.__smokeRuntimeErrors) ? window.__smokeRuntimeErrors : [],
      })`);
      assert(
        consoleErrors.length === 0,
        `console.error=${consoleErrors.length}: ${consoleErrors.slice(0, 5).join(' | ')}`,
      );
      assert(
        exceptions.length === 0,
        `未捕获异常=${exceptions.length}: ${exceptions.slice(0, 5).join(' | ')}`,
      );
      assert(
        runtimeErrors.errors.length === 0,
        `页面 runtimeError=${runtimeErrors.errors.length}: ${runtimeErrors.errors.slice(0, 5).join(' | ')}`,
      );
      return `console.error=0, exceptions=0, runtimeErrors=0`;
    });

    await addCheck('CLI：aitoolbox status / cli list / gateway status 退出 0 且 dataDir 指向隔离目录', async () => {
      const runCli = (args) => {
        const result = spawnSync(cliBinary, [...args, '--json'], {
          cwd: projectRoot,
          env: {
            ...process.env,
            AI_TOOLBOX_CONTROL_FILE: controlFile,
            AI_TOOLBOX_DATA_DIR: dataDir,
            HOME: path.join(tempRoot, 'home'),
            USERPROFILE: path.join(tempRoot, 'home'),
          },
          encoding: 'utf8',
          timeout: 60000,
          windowsHide: true,
        });
        let body = null;
        try {
          body = result.stdout ? JSON.parse(result.stdout) : null;
        } catch {
          body = result.stdout;
        }
        return { code: result.status, body, stderr: (result.stderr ?? '').trim() };
      };

      const status = runCli(['status']);
      assert(
        status.code === 0,
        `aitoolbox status 退出码 ${status.code}: ${status.stderr || JSON.stringify(status.body)}`,
      );
      assert(status.body?.running === true, `status.running 非 true: ${JSON.stringify(status.body)}`);
      assert(
        path.resolve(String(status.body?.dataDir ?? '')).toLowerCase() ===
          path.resolve(dataDir).toLowerCase(),
        `status.dataDir 未指向隔离目录: ${status.body?.dataDir}`,
      );
      assert(
        status.body?.pid === desktopEntry.child.pid,
        `status.pid=${status.body?.pid} 与桌面 pid=${desktopEntry.child.pid} 不一致（可能连到了正式版）`,
      );
      if (status.body?.discoveryFile) {
        assert(
          path.resolve(String(status.body.discoveryFile)).toLowerCase() ===
            path.resolve(controlFile).toLowerCase(),
          `status.discoveryFile 未指向隔离 control.json: ${status.body.discoveryFile}`,
        );
      }

      const cliList = runCli(['cli', 'list']);
      assert(
        cliList.code === 0,
        `aitoolbox cli list 退出码 ${cliList.code}: ${cliList.stderr || JSON.stringify(cliList.body)}`,
      );
      const clis = Array.isArray(cliList.body?.clis) ? cliList.body.clis : null;
      assert(clis && clis.length >= 10, `cli list 结果异常: ${JSON.stringify(cliList.body).slice(0, 200)}`);

      const gatewayStatus = runCli(['gateway', 'status']);
      assert(
        gatewayStatus.code === 0,
        `aitoolbox gateway status 退出码 ${gatewayStatus.code}: ${gatewayStatus.stderr || JSON.stringify(gatewayStatus.body)}`,
      );
      assert(
        typeof gatewayStatus.body?.running === 'boolean',
        `gateway status 响应缺少 running: ${JSON.stringify(gatewayStatus.body).slice(0, 200)}`,
      );
      return `status pid=${status.body.pid} exit0, cli list=${clis.length} exit0, gateway status running=${gatewayStatus.body.running} exit0`;
    });

    await addCheck('退出：优雅调用 exit_app 并观察到进程退出码 0（仅本脚本 spawn 的 PID）', async () => {
      try {
        await cdp.evaluate(
          `(() => { try { window.__TAURI_INTERNALS__.invoke('exit_app', {}).catch(() => {}); } catch (error) {} return true; })()`,
          { timeoutMs: 5000 },
        );
      } catch {
        // IPC 可能在退出时断开，忽略
      }
      const exitInfo = await waitFor(
        async () => {
          if (!desktopEntry.exited) return null;
          return desktopEntry.exitInfo ?? { code: -1, signal: null };
        },
        { timeoutMs: 20000, intervalMs: 200, label: '桌面进程优雅退出' },
      );
      assert(exitInfo.code === 0, `桌面进程退出码非 0: ${JSON.stringify(exitInfo)}`);
      gracefulExitObserved = true;
      return `exit code=${exitInfo.code}, pid=${desktopEntry.child.pid}`;
    });
  } catch (error) {
    fatalError = error;
    console.error(`[verify-desktop-smoke] 流程失败: ${error.stack ?? error}`);
  } finally {
    // 清理：只终止本脚本 spawn 的进程
    if (cdp) cdp.close();
    const cleanupIssues = [];
    if (desktopEntry && !desktopEntry.exited) {
      killProcessTree(desktopEntry.child.pid);
      await waitFor(
        async () => desktopEntry.exited,
        { timeoutMs: 5000, intervalMs: 100, label: '强制退出桌面进程' },
      ).catch(() => {
        cleanupIssues.push(`桌面进程未能退出: pid=${desktopEntry.child.pid}`);
      });
    }
    if (desktopLogFd !== null) {
      try {
        fs.closeSync(desktopLogFd);
      } catch {
        // ignore
      }
    }
    for (const entry of [...activeChildren.values()]) {
      if (!entry.exited) {
        killProcessTree(entry.child.pid);
      }
    }

    // 清理临时 scheme 注册表键（绝不触碰正式版 aitoolbox 键）
    if (isWindows && patchedScheme && patchedScheme !== 'aitoolbox') {
      const schemeKey = `HKCU\\Software\\Classes\\${patchedScheme}`;
      if (queryRegistry(schemeKey).exists) {
        const removed = deleteRegistryKey(schemeKey);
        if (!removed) cleanupIssues.push(`临时 deep-link 注册表键未删除: ${schemeKey}`);
      }
    }

    // 清理 patched identifier 对应的配置/本地目录（只删除补丁前不存在的目录）
    for (const dir of [patchedConfigDir, patchedLocalDir]) {
      if (!dir) continue;
      if (fs.existsSync(dir)) {
        let removed = false;
        for (let attempt = 0; attempt < 4; attempt += 1) {
          try {
            fs.rmSync(dir, { recursive: true, force: true, maxRetries: 4, retryDelay: 250 });
          } catch {
            // retry
          }
          if (!fs.existsSync(dir)) {
            removed = true;
            break;
          }
          await sleep(300);
        }
        if (!removed) cleanupIssues.push(`遗留临时配置目录: ${dir}`);
      }
    }

    // 清理整个临时目录
    let tempRemoved = false;
    for (let attempt = 0; attempt < 5; attempt += 1) {
      try {
        fs.rmSync(tempRoot, { recursive: true, force: true, maxRetries: 6, retryDelay: 300 });
      } catch {
        // retry
      }
      if (!fs.existsSync(tempRoot)) {
        tempRemoved = true;
        break;
      }
      await sleep(400);
    }
    if (!tempRemoved) cleanupIssues.push(`临时目录未清理干净: ${tempRoot}`);

    // 安全不变量校验：正式版进程、Run 键、aitoolbox scheme、已安装 CLI 前后不变
    const postSafety = captureSafetySnapshot();
    const safetyIssues = [];
    if (!gracefulExitObserved) {
      // 仅作为说明，不单独判定失败；流程失败已在对应检查项记录
    }
    if (preSafety.runKey.exists !== postSafety.runKey.exists || preSafety.runKey.text !== postSafety.runKey.text) {
      safetyIssues.push(
        `HKCU Run "AI Toolbox" 发生变化: before=${JSON.stringify(preSafety.runKey)} after=${JSON.stringify(postSafety.runKey)}`,
      );
    }
    if (
      preSafety.prodScheme.exists !== postSafety.prodScheme.exists ||
      preSafety.prodScheme.text !== postSafety.prodScheme.text
    ) {
      safetyIssues.push(
        `正式版 deep-link 注册表 aitoolbox 发生变化: before=${preSafety.prodScheme.text.slice(0, 120)} after=${postSafety.prodScheme.text.slice(0, 120)}`,
      );
    }
    if (
      (preSafety.installedCli?.sha256 ?? null) !== (postSafety.installedCli?.sha256 ?? null) ||
      (preSafety.installedCli?.size ?? null) !== (postSafety.installedCli?.size ?? null)
    ) {
      safetyIssues.push('本机已安装 aitoolbox CLI 文件被修改');
    }
    const postProcessMap = new Map(postSafety.processes.map((item) => [item.pid, item.exe]));
    for (const proc of preSafety.processes) {
      if (!postProcessMap.has(proc.pid)) {
        safetyIssues.push(`原有正式版进程 PID=${proc.pid} 不再存在`);
      } else if (
        proc.exe &&
        postProcessMap.get(proc.pid) &&
        proc.exe.toLowerCase() !== String(postProcessMap.get(proc.pid)).toLowerCase()
      ) {
        safetyIssues.push(`原有进程 PID=${proc.pid} 可执行文件路径变化`);
      }
    }
    for (const proc of postSafety.processes) {
      if (proc.exe && path.resolve(proc.exe).toLowerCase().startsWith(path.resolve(tempRoot).toLowerCase())) {
        safetyIssues.push(`临时桌面进程仍在运行: PID=${proc.pid} ${proc.exe}`);
      }
    }

    const cleanupPass = cleanupIssues.length === 0 && safetyIssues.length === 0;
    const cleanupDetail = [
      `tempDirRemoved=${tempRemoved}`,
      `gracefulExit=${gracefulExitObserved}`,
      `prodProcessesBefore=${preSafety.processes.length}`,
      `prodProcessesAfter=${postSafety.processes.length}`,
      ...cleanupIssues,
      ...safetyIssues,
    ].join('; ');
    checks.push({
      label: '清理与安全不变量：临时目录/注册表/正式版进程与已安装 CLI 未受影响',
      ok: cleanupPass,
      detail: cleanupDetail,
    });

    if (fatalError) {
      // 已经记录具体失败项
    }
    printSummary();
    const failed = checks.filter((check) => !check.ok).length;
    process.exit(failed === 0 && !fatalError ? 0 : 1);
  }
}

main().catch((error) => {
  console.error(`[verify-desktop-smoke] 未捕获失败: ${error?.stack ?? error}`);
  printSummary();
  process.exit(1);
});
