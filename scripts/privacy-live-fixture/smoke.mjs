#!/usr/bin/env node
/**
 * Self-test for scripts/privacy-live-fixture/server.mjs.
 *
 * Starts the fixture on an ephemeral port and exercises JSON + SSE for all four
 * wire protocols, plus captures, reset, config overrides, failover, forced SSE,
 * byte-sized SSE chunks, a dropped stream, delay and error status overrides.
 *
 * Usage: node scripts/privacy-live-fixture/smoke.mjs
 */
import { spawn } from 'node:child_process';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const SERVER_PATH = path.join(SCRIPT_DIR, 'server.mjs');
const ECHO_TEXT =
  'Hello Alice alice@example.com __AITB_PRIV_0123456789abcdef__';
const GEMINI_MODEL = 'gemini-fixture';

function check(condition, message) {
  if (!condition) throw new Error(message);
}

function startFixture() {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [SERVER_PATH, '--port', '0'], {
      stdio: ['ignore', 'pipe', 'pipe'],
      windowsHide: true,
    });
    let stdout = '';
    let stderr = '';
    let settled = false;
    const timer = setTimeout(() => {
      if (settled) return;
      settled = true;
      child.kill();
      reject(new Error(`fixture did not start within 10s: ${stderr}`));
    }, 10000);

    child.stdout.setEncoding('utf8');
    child.stdout.on('data', (chunk) => {
      stdout += chunk;
      const match = stdout.match(/^LISTENING (\d+)\s*$/m);
      if (match && !settled) {
        settled = true;
        clearTimeout(timer);
        resolve({
          child,
          port: Number(match[1]),
          stderr: () => stderr,
        });
      }
    });
    child.stderr.setEncoding('utf8');
    child.stderr.on('data', (chunk) => {
      stderr += chunk;
    });
    child.on('error', (error) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      reject(error);
    });
    child.on('exit', (code) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      reject(new Error(`fixture exited before LISTENING (code ${code}): ${stderr}`));
    });
  });
}

function baseUrl(port, pathname) {
  return `http://127.0.0.1:${port}${pathname}`;
}

async function getJson(port, pathname) {
  const response = await fetch(baseUrl(port, pathname));
  const body = await response.json();
  return { response, body };
}

async function postJson(port, pathname, body, headers = {}) {
  return fetch(baseUrl(port, pathname), {
    method: 'POST',
    headers: { 'content-type': 'application/json', ...headers },
    body: JSON.stringify(body),
  });
}

async function reset(port) {
  const response = await postJson(port, '/__control/reset', {});
  check(response.status === 200, `reset returned ${response.status}`);
}

async function configure(port, patch) {
  const response = await postJson(port, '/__control/config', patch);
  const body = await response.json();
  check(
    response.status === 200,
    `config ${JSON.stringify(patch)} returned ${response.status}: ${JSON.stringify(body)}`,
  );
  return body;
}

function parseSse(text) {
  const events = [];
  for (const block of text.split('\n\n')) {
    if (!block.trim()) continue;
    let eventName = null;
    const dataLines = [];
    for (const rawLine of block.split('\n')) {
      const line = rawLine.replace(/\r$/, '');
      if (line.startsWith('event:')) {
        eventName = line.slice('event:'.length).trim();
      } else if (line.startsWith('data:')) {
        dataLines.push(line.slice('data:'.length).replace(/^ /, ''));
      }
    }
    if (dataLines.length === 0) continue;
    const rawData = dataLines.join('\n');
    let data = rawData;
    if (rawData !== '[DONE]') {
      try {
        data = JSON.parse(rawData);
      } catch {
        data = rawData;
      }
    }
    events.push({ event: eventName, data });
  }
  return events;
}

function anthropicStreamText(events) {
  return events
    .filter((entry) => entry.data?.type === 'content_block_delta')
    .map((entry) => entry.data?.delta?.text ?? '')
    .join('');
}

function chatStreamText(events) {
  let text = '';
  for (const entry of events) {
    if (entry.data === '[DONE]') continue;
    const content = entry.data?.choices?.[0]?.delta?.content;
    if (typeof content === 'string') text += content;
  }
  return text;
}

function responsesStreamText(events) {
  return events
    .filter((entry) => entry.data?.type === 'response.output_text.delta')
    .map((entry) => entry.data?.delta ?? '')
    .join('');
}

function geminiStreamText(events) {
  let text = '';
  for (const entry of events) {
    const parts = entry.data?.candidates?.[0]?.content?.parts;
    if (!Array.isArray(parts)) continue;
    for (const part of parts) {
      if (typeof part?.text === 'string') text += part.text;
    }
  }
  return text;
}

async function getCaptures(port) {
  const { body } = await getJson(port, '/__control/captures');
  check(Array.isArray(body.captures), 'captures response must contain an array');
  return body.captures;
}

async function expectSseResponse(port, pathname, body) {
  const response = await postJson(port, pathname, body);
  check(response.status === 200, `${pathname} SSE returned ${response.status}`);
  check(
    (response.headers.get('content-type') ?? '').includes('text/event-stream'),
    `${pathname} must return text/event-stream`,
  );
  return parseSse(await response.text());
}

const anthropicBody = {
  model: 'claude-fixture',
  max_tokens: 128,
  messages: [{ role: 'user', content: [{ type: 'text', text: ECHO_TEXT }] }],
};
const chatBody = {
  model: 'gpt-fixture',
  messages: [{ role: 'user', content: ECHO_TEXT }],
};
const responsesBody = {
  model: 'gpt-fixture',
  input: [
    {
      type: 'message',
      role: 'user',
      content: [{ type: 'input_text', text: ECHO_TEXT }],
    },
  ],
};
const geminiBody = {
  contents: [{ role: 'user', parts: [{ text: ECHO_TEXT }] }],
};

async function runTests(port) {
  let passed = 0;
  const step = async (name, run) => {
    await run();
    passed += 1;
    console.log(`ok ${passed} - ${name}`);
  };

  await step('health, root and model discovery', async () => {
    const health = await getJson(port, '/__health');
    check(health.body.ok === true, 'health must be ok');
    const root = await getJson(port, '/');
    check(root.body.ok === true, 'root must be ok');
    const models = await getJson(port, '/v1/models');
    check(models.body.data?.[0]?.id === 'fixture-model', 'OpenAI model list mismatch');
    const geminiModels = await getJson(port, '/v1beta/models');
    check(
      geminiModels.body.models?.[0]?.name === 'models/fixture-model',
      'Gemini model list mismatch',
    );
  });

  await step('four protocols: JSON and SSE echo the request text', async () => {
    await reset(port);

    const anthropicJsonResponse = await postJson(port, '/v1/messages', anthropicBody);
    check(anthropicJsonResponse.status === 200, 'Anthropic JSON status');
    const anthropicJson = await anthropicJsonResponse.json();
    check(
      anthropicJson.content?.[0]?.text === ECHO_TEXT,
      'Anthropic JSON must echo the text',
    );

    const anthropicEvents = await expectSseResponse(port, '/v1/messages', {
      ...anthropicBody,
      stream: true,
    });
    check(
      anthropicStreamText(anthropicEvents) === ECHO_TEXT,
      'Anthropic SSE must echo the text',
    );
    check(
      anthropicEvents.some((entry) => entry.data?.type === 'message_start'),
      'Anthropic SSE needs message_start',
    );
    check(
      anthropicEvents.some((entry) => entry.data?.type === 'message_stop'),
      'Anthropic SSE needs message_stop',
    );

    const chatJsonResponse = await postJson(port, '/v1/chat/completions', chatBody);
    check(chatJsonResponse.status === 200, 'Chat JSON status');
    const chatJson = await chatJsonResponse.json();
    check(
      chatJson.choices?.[0]?.message?.content === ECHO_TEXT,
      'Chat JSON must echo the text',
    );

    const chatEvents = await expectSseResponse(port, '/v1/chat/completions', {
      ...chatBody,
      stream: true,
    });
    check(chatStreamText(chatEvents) === ECHO_TEXT, 'Chat SSE must echo the text');
    check(
      chatEvents.some((entry) => entry.data === '[DONE]'),
      'Chat SSE needs [DONE]',
    );

    const responsesJsonResponse = await postJson(port, '/v1/responses', responsesBody);
    check(responsesJsonResponse.status === 200, 'Responses JSON status');
    const responsesJson = await responsesJsonResponse.json();
    check(
      responsesJson.output?.[0]?.content?.[0]?.text === ECHO_TEXT,
      'Responses JSON must echo the text',
    );

    const responsesEvents = await expectSseResponse(port, '/v1/responses', {
      ...responsesBody,
      stream: true,
    });
    check(
      responsesStreamText(responsesEvents) === ECHO_TEXT,
      'Responses SSE must echo the text',
    );
    check(
      responsesEvents.some((entry) => entry.data?.type === 'response.completed'),
      'Responses SSE needs response.completed',
    );

    const geminiJsonResponse = await postJson(
      port,
      `/v1beta/models/${GEMINI_MODEL}:generateContent`,
      geminiBody,
    );
    check(geminiJsonResponse.status === 200, 'Gemini JSON status');
    const geminiJson = await geminiJsonResponse.json();
    check(
      geminiJson.candidates?.[0]?.content?.parts?.[0]?.text === ECHO_TEXT,
      'Gemini JSON must echo the text',
    );

    const geminiEvents = await expectSseResponse(
      port,
      `/v1beta/models/${GEMINI_MODEL}:streamGenerateContent?alt=sse`,
      geminiBody,
    );
    check(
      geminiStreamText(geminiEvents) === ECHO_TEXT,
      'Gemini SSE must echo the text',
    );
    check(
      geminiEvents.some(
        (entry) => entry.data?.candidates?.[0]?.finishReason === 'STOP',
      ),
      'Gemini SSE needs finishReason STOP',
    );
  });

  await step('captures record sequence, path, protocol, body and SSE flag', async () => {
    const captures = await getCaptures(port);
    check(captures.length === 8, `expected 8 captures, got ${captures.length}`);
    const expected = [
      ['anthropic_messages', '/v1/messages', false],
      ['anthropic_messages', '/v1/messages', true],
      ['openai_chat', '/v1/chat/completions', false],
      ['openai_chat', '/v1/chat/completions', true],
      ['openai_responses', '/v1/responses', false],
      ['openai_responses', '/v1/responses', true],
      ['gemini_native', `/v1beta/models/${GEMINI_MODEL}:generateContent`, false],
      [
        'gemini_native',
        `/v1beta/models/${GEMINI_MODEL}:streamGenerateContent?alt=sse`,
        true,
      ],
    ];
    expected.forEach(([protocol, pathname, isSse], index) => {
      const capture = captures[index];
      check(capture.seq === index + 1, `capture ${index + 1} seq mismatch`);
      check(capture.method === 'POST', `capture ${index + 1} method mismatch`);
      check(capture.protocol === protocol, `capture ${index + 1} protocol mismatch`);
      check(capture.path === pathname, `capture ${index + 1} path mismatch`);
      check(capture.isSse === isSse, `capture ${index + 1} isSse mismatch`);
      check(capture.bodyParsed === true, `capture ${index + 1} body should parse`);
      check(capture.rawBody.includes(ECHO_TEXT), `capture ${index + 1} rawBody mismatch`);
      check(capture.text.includes(ECHO_TEXT), `capture ${index + 1} text mismatch`);
      check(
        String(capture.headers?.['content-type']).includes('application/json'),
        `capture ${index + 1} content-type missing`,
      );
      check(
        Number.isFinite(Date.parse(capture.timestamp)),
        `capture ${index + 1} timestamp invalid`,
      );
    });
  });

  await step('reset clears captures and config', async () => {
    await reset(port);
    const captures = await getCaptures(port);
    check(captures.length === 0, 'reset must clear captures');
  });

  await step('config echoText overrides only the response, not the capture', async () => {
    await reset(port);
    await configure(port, { echoText: 'CONFIG_ECHO_123' });
    const response = await postJson(port, '/v1/chat/completions', chatBody);
    const body = await response.json();
    check(body.choices?.[0]?.message?.content === 'CONFIG_ECHO_123', 'echoText not applied');
    const [capture] = await getCaptures(port);
    check(capture.text.includes(ECHO_TEXT), 'capture must keep the request text');
    await reset(port);
  });

  await step('failFirst returns failStatus once, then succeeds', async () => {
    await reset(port);
    await configure(port, { failFirst: 1, failStatus: 503 });
    const first = await postJson(port, '/v1/chat/completions', chatBody);
    check(first.status === 503, `first request should return 503, got ${first.status}`);
    const firstBody = await first.json();
    check(typeof firstBody.error?.message === 'string', 'failure body needs an error');
    const second = await postJson(port, '/v1/chat/completions', chatBody);
    check(second.status === 200, `second request should succeed, got ${second.status}`);
    const captures = await getCaptures(port);
    check(captures.length === 2, `both attempts should be captured, got ${captures.length}`);
    check(captures[0].isSse === false, 'failed request is not an SSE response');
    await reset(port);
  });

  await step('forceSse turns a non-stream request into an SSE response', async () => {
    await reset(port);
    await configure(port, { forceSse: true });
    const events = await expectSseResponse(port, '/v1/chat/completions', chatBody);
    check(chatStreamText(events) === ECHO_TEXT, 'forced SSE must echo the text');
    const [capture] = await getCaptures(port);
    check(capture.streamRequested === false, 'request did not ask for streaming');
    check(capture.isSse === true, 'capture should record the forced SSE response');
    await reset(port);
  });

  await step('sseChunkSize splits bytes without corrupting the stream', async () => {
    await reset(port);
    await configure(port, { sseChunkSize: 7 });
    const events = await expectSseResponse(port, '/v1/messages', {
      ...anthropicBody,
      stream: true,
    });
    check(
      anthropicStreamText(events) === ECHO_TEXT,
      'split SSE must still reconstruct the text',
    );
    check(
      events.some((entry) => entry.data?.type === 'message_stop'),
      'split SSE needs message_stop',
    );
    await reset(port);
  });

  await step('dropAfterChunks truncates the stream and the server stays alive', async () => {
    await reset(port);
    await configure(port, { dropAfterChunks: 1 });
    let streamText = '';
    let failed = false;
    try {
      const response = await postJson(port, '/v1/messages', {
        ...anthropicBody,
        stream: true,
      });
      streamText = await response.text();
    } catch {
      failed = true;
    }
    check(
      failed || !streamText.includes('message_stop'),
      'dropped stream must not contain a terminal event',
    );
    const health = await getJson(port, '/__health');
    check(health.body.ok === true, 'server must survive a dropped stream');
    await reset(port);
  });

  await step('delayMs delays the response', async () => {
    await reset(port);
    await configure(port, { delayMs: 120 });
    const startedAt = Date.now();
    const response = await postJson(port, '/v1/chat/completions', chatBody);
    check(response.status === 200, 'delayed request should succeed');
    await response.json();
    const elapsed = Date.now() - startedAt;
    check(elapsed >= 90, `delayMs not applied (elapsed ${elapsed}ms)`);
    await reset(port);
  });

  await step('status override returns an error envelope', async () => {
    await reset(port);
    await configure(port, { status: 429 });
    const response = await postJson(port, '/v1/chat/completions', chatBody);
    check(response.status === 429, `expected 429, got ${response.status}`);
    const body = await response.json();
    check(typeof body.error?.message === 'string', 'status override needs an error body');
    await reset(port);
  });

  await step('invalid config keys and invalid JSON are rejected', async () => {
    await reset(port);
    const badConfig = await postJson(port, '/__control/config', { unknownKey: true });
    check(badConfig.status === 400, 'unknown config key must be rejected');
    const badJson = await fetch(baseUrl(port, '/v1/chat/completions'), {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: '{"messages":',
    });
    check(badJson.status === 400, 'invalid JSON body must be rejected');
    const captures = await getCaptures(port);
    check(captures.length === 1, 'invalid JSON request should still be captured');
    check(captures[0].bodyParsed === false, 'capture should record the parse failure');
    await reset(port);
  });

  return passed;
}

let fixture = null;
let exitCode = 0;
try {
  fixture = await startFixture();
  console.log(`fixture listening on 127.0.0.1:${fixture.port}`);
  const passed = await runTests(fixture.port);
  console.log(`\n${passed} checks passed`);
} catch (error) {
  exitCode = 1;
  console.error(`\nFAILED: ${error.stack ?? error.message}`);
  if (fixture?.stderr()) {
    console.error(`\nfixture stderr:\n${fixture.stderr()}`);
  }
} finally {
  if (fixture) fixture.child.kill();
}
process.exit(exitCode);