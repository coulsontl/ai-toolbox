#!/usr/bin/env node
/**
 * Local multi-protocol fixture server for AI Toolbox Gateway privacy live tests.
 *
 * It implements just enough of four wire protocols to round-trip business text:
 *   - Anthropic Messages        POST /v1/messages
 *   - OpenAI Chat Completions   POST /v1/chat/completions
 *   - OpenAI Responses          POST /v1/responses
 *   - Gemini Native             POST /v1beta/models/<model>:generateContent
 *                                      /v1beta/models/<model>:streamGenerateContent
 *
 * Requests are captured in memory and exposed through /__control/captures.
 * Nothing is written to disk, no authentication is checked, and no upstream
 * service is contacted. This is a test fixture, not a provider simulator.
 */
import http from 'node:http';
import process from 'node:process';

const LOOPBACK_HOST = '127.0.0.1';
const DEFAULT_MODEL_ID = 'fixture-model';
const MAX_INFERENCE_BODY_BYTES = 16 * 1024 * 1024;
const MAX_CONTROL_BODY_BYTES = 1024 * 1024;
const MAX_CAPTURES = 5000;
const MAX_DELAY_MS = 120000;

const DEFAULT_CONFIG = {
  status: null,
  delayMs: 0,
  failFirst: 0,
  failStatus: 503,
  sseChunkSize: 0,
  forceSse: false,
  echoText: null,
  dropAfterChunks: 0,
};
const CONFIG_KEYS = new Set(Object.keys(DEFAULT_CONFIG));

let state = createState();

function createState() {
  return {
    captures: [],
    nextSeq: 1,
    config: { ...DEFAULT_CONFIG },
    failServed: 0,
  };
}

function printUsage() {
  process.stdout.write('Usage: node server.mjs [--port <0-65535>]\n');
}

function parsePort(value) {
  if (!/^\d+$/.test(String(value))) {
    throw new Error('--port must be an integer between 0 and 65535');
  }
  const port = Number(value);
  if (!Number.isInteger(port) || port < 0 || port > 65535) {
    throw new Error('--port must be an integer between 0 and 65535');
  }
  return port;
}

function parseArgs(argv) {
  let port = 0;
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === '--port') {
      port = parsePort(argv[index + 1]);
      index += 1;
    } else if (arg.startsWith('--port=')) {
      port = parsePort(arg.slice('--port='.length));
    } else if (arg === '--help' || arg === '-h') {
      printUsage();
      process.exit(0);
    } else {
      throw new Error(`unknown argument: ${arg}`);
    }
  }
  return { port };
}

function sleep(milliseconds) {
  return new Promise((resolve) => setTimeout(resolve, milliseconds));
}

function readRequestBody(req, limit) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    let total = 0;
    let failed = false;
    const onData = (chunk) => {
      if (failed) return;
      total += chunk.length;
      if (total > limit) {
        failed = true;
        req.off('data', onData);
        req.resume();
        const error = new Error(`request body exceeds ${limit} bytes`);
        error.statusCode = 413;
        reject(error);
        return;
      }
      chunks.push(chunk);
    };
    req.on('data', onData);
    req.on('end', () => {
      if (!failed) resolve(Buffer.concat(chunks));
    });
    req.on('error', (error) => {
      if (!failed) reject(error);
    });
  });
}

function drainRequest(req) {
  if (req.readableEnded) return Promise.resolve();
  req.resume();
  return new Promise((resolve) => {
    req.once('end', resolve);
    req.once('error', resolve);
  });
}

function decodeRawBody(buffer) {
  if (buffer.length === 0) {
    return { rawBody: '', rawEncoding: 'utf8' };
  }
  const text = buffer.toString('utf8');
  if (Buffer.from(text, 'utf8').equals(buffer)) {
    return { rawBody: text, rawEncoding: 'utf8' };
  }
  return { rawBody: buffer.toString('base64'), rawEncoding: 'base64' };
}

function parseJsonBody(buffer) {
  const text = buffer.toString('utf8');
  if (!text.trim()) {
    return { ok: true, value: {}, empty: true };
  }
  try {
    return { ok: true, value: JSON.parse(text), empty: false };
  } catch (error) {
    return { ok: false, value: null, empty: false, error: error.message };
  }
}

function normalizeHeaders(headers) {
  const normalized = {};
  for (const [key, value] of Object.entries(headers)) {
    normalized[key.toLowerCase()] = value;
  }
  return normalized;
}

function stringifyValue(value) {
  if (value === undefined || value === null) return undefined;
  if (typeof value === 'string') return value;
  try {
    return JSON.stringify(value);
  } catch {
    return undefined;
  }
}

function pushText(target, value) {
  if (typeof value === 'string' && value.length > 0) {
    target.push(value);
  }
}

function extractAnthropicText(body) {
  const parts = [];
  if (typeof body?.system === 'string') {
    pushText(parts, body.system);
  } else if (Array.isArray(body?.system)) {
    for (const block of body.system) pushText(parts, block?.text);
  }
  if (!Array.isArray(body?.messages)) return parts;
  for (const message of body.messages) {
    const content = message?.content;
    if (typeof content === 'string') {
      pushText(parts, content);
      continue;
    }
    if (!Array.isArray(content)) continue;
    for (const block of content) {
      if (!block || typeof block !== 'object') continue;
      if (block.type === 'text' || block.type === 'thinking') {
        pushText(parts, block.text);
      } else if (block.type === 'tool_use') {
        pushText(parts, stringifyValue(block.input));
      } else if (block.type === 'tool_result') {
        if (typeof block.content === 'string') {
          pushText(parts, block.content);
        } else if (Array.isArray(block.content)) {
          for (const inner of block.content) pushText(parts, inner?.text);
        }
      }
    }
  }
  return parts;
}

function extractChatText(body) {
  const parts = [];
  if (!Array.isArray(body?.messages)) return parts;
  for (const message of body.messages) {
    const content = message?.content;
    if (typeof content === 'string') {
      pushText(parts, content);
    } else if (Array.isArray(content)) {
      for (const part of content) {
        if (typeof part === 'string') {
          pushText(parts, part);
        } else if (part && typeof part === 'object') {
          pushText(parts, part.text);
        }
      }
    }
    if (Array.isArray(message?.tool_calls)) {
      for (const call of message.tool_calls) {
        pushText(parts, call?.function?.arguments);
      }
    }
  }
  return parts;
}

function extractResponsesText(body) {
  const parts = [];
  pushText(parts, body?.instructions);
  const input = body?.input;
  if (typeof input === 'string') {
    pushText(parts, input);
    return parts;
  }
  if (!Array.isArray(input)) return parts;
  for (const item of input) {
    if (typeof item === 'string') {
      pushText(parts, item);
      continue;
    }
    if (!item || typeof item !== 'object') continue;
    if (item.role || item.type === 'message') {
      if (typeof item.content === 'string') {
        pushText(parts, item.content);
      } else if (Array.isArray(item.content)) {
        for (const part of item.content) {
          if (typeof part === 'string') pushText(parts, part);
          else if (part && typeof part === 'object') pushText(parts, part.text);
        }
      }
    } else if (item.type === 'function_call' || item.type === 'custom_tool_call') {
      pushText(parts, item.arguments ?? item.input);
    } else if (
      item.type === 'function_call_output' ||
      item.type === 'custom_tool_call_output'
    ) {
      if (typeof item.output === 'string') {
        pushText(parts, item.output);
      } else if (Array.isArray(item.output)) {
        for (const part of item.output) pushText(parts, part?.text);
      }
    }
  }
  return parts;
}

function extractGeminiText(body) {
  const parts = [];
  if (Array.isArray(body?.systemInstruction?.parts)) {
    for (const part of body.systemInstruction.parts) pushText(parts, part?.text);
  }
  if (!Array.isArray(body?.contents)) return parts;
  for (const content of body.contents) {
    if (!Array.isArray(content?.parts)) continue;
    for (const part of content.parts) {
      if (!part || typeof part !== 'object') continue;
      pushText(parts, part.text);
      if (part.functionCall) pushText(parts, stringifyValue(part.functionCall.args));
      if (part.functionResponse) pushText(parts, stringifyValue(part.functionResponse.response));
    }
  }
  return parts;
}

function extractBusinessText(protocol, body) {
  switch (protocol) {
    case 'anthropic_messages':
      return extractAnthropicText(body);
    case 'openai_chat':
      return extractChatText(body);
    case 'openai_responses':
      return extractResponsesText(body);
    case 'gemini_native':
      return extractGeminiText(body);
    default:
      return [];
  }
}

function detectProtocol(pathname) {
  if (pathname === '/v1/messages') return 'anthropic_messages';
  if (pathname === '/v1/chat/completions') return 'openai_chat';
  if (pathname === '/v1/responses') return 'openai_responses';
  if (
    /^\/v1(?:beta|alpha)?\/models\/[^/:]+:(?:generateContent|streamGenerateContent)$/.test(
      pathname,
    )
  ) {
    return 'gemini_native';
  }
  return null;
}

function clientWantsSse(protocol, pathname, searchParams, body) {
  if (protocol === 'gemini_native') {
    return (
      pathname.endsWith(':streamGenerateContent') || searchParams.get('alt') === 'sse'
    );
  }
  return body?.stream === true;
}

function modelFromRequest(protocol, body, pathname) {
  if (protocol === 'gemini_native') {
    const match = pathname.match(/\/models\/([^/:]+):/);
    if (match) return decodeURIComponent(match[1]);
  }
  if (typeof body?.model === 'string' && body.model.trim()) {
    return body.model.trim();
  }
  return DEFAULT_MODEL_ID;
}

function estimateTokens(text) {
  return Math.max(1, Math.ceil(Array.from(text ?? '').length / 4));
}

function splitText(text, maxCharacters = 48) {
  if (!text) return [''];
  const characters = Array.from(text);
  const parts = [];
  for (let index = 0; index < characters.length; index += maxCharacters) {
    parts.push(characters.slice(index, index + maxCharacters).join(''));
  }
  return parts;
}

function buildCapture({ req, pathname, search, protocol, buffer, body, bodyParseError, isSse, streamRequested }) {
  const seq = state.nextSeq;
  state.nextSeq += 1;
  const { rawBody, rawEncoding } = decodeRawBody(buffer);
  const businessText = extractBusinessText(protocol, body);
  return {
    seq,
    timestamp: new Date().toISOString(),
    method: req.method,
    path: pathname + search,
    pathname,
    protocol,
    headers: normalizeHeaders(req.headers),
    rawBody,
    rawEncoding,
    bodyParsed: bodyParseError === null,
    bodyParseError,
    body,
    businessText,
    text: businessText.join('\n'),
    streamRequested,
    isSse,
    remoteAddress: req.socket.remoteAddress ?? null,
  };
}

function rememberCapture(capture) {
  if (state.captures.length >= MAX_CAPTURES) state.captures.shift();
  state.captures.push(capture);
}

function sendJson(res, status, payload) {
  const body = Buffer.from(JSON.stringify(payload), 'utf8');
  res.writeHead(status, {
    'content-type': 'application/json; charset=utf-8',
    'content-length': body.length,
    'cache-control': 'no-store',
  });
  res.end(body);
}

function buildErrorBody(protocol, status, message) {
  if (protocol === 'anthropic_messages') {
    return {
      type: 'error',
      error: {
        type: status === 429 ? 'rate_limit_error' : 'api_error',
        message,
      },
    };
  }
  if (protocol === 'gemini_native') {
    return {
      error: {
        code: status,
        message,
        status: status === 429 ? 'RESOURCE_EXHAUSTED' : 'UNAVAILABLE',
      },
    };
  }
  return {
    error: {
      message,
      type: 'fixture_error',
      code: 'fixture_failure',
    },
  };
}

function sseData(payload) {
  return `data: ${JSON.stringify(payload)}\n\n`;
}

function sseEvent(eventName, payload) {
  return `event: ${eventName}\ndata: ${JSON.stringify(payload)}\n\n`;
}

function buildResponseMeta(protocol, capture, body, echo) {
  const id =
    protocol === 'anthropic_messages'
      ? `msg_fixture_${capture.seq}`
      : protocol === 'openai_chat'
        ? `chatcmpl-fixture-${capture.seq}`
        : protocol === 'openai_responses'
          ? `resp_fixture_${capture.seq}`
          : `gemini_fixture_${capture.seq}`;
  return {
    seq: capture.seq,
    id,
    itemId: `msg_fixture_${capture.seq}`,
    model: modelFromRequest(protocol, body, capture.pathname),
    created: Math.floor(Date.now() / 1000),
    inputTokens: estimateTokens(capture.text),
    outputTokens: estimateTokens(echo),
    includeUsage: body?.stream_options?.include_usage === true,
  };
}

function anthropicJson(meta, echo) {
  return {
    id: meta.id,
    type: 'message',
    role: 'assistant',
    model: meta.model,
    content: [{ type: 'text', text: echo }],
    stop_reason: 'end_turn',
    stop_sequence: null,
    usage: {
      input_tokens: meta.inputTokens,
      output_tokens: meta.outputTokens,
    },
  };
}

function anthropicFrames(meta, echo) {
  const frames = [
    sseEvent('message_start', {
      type: 'message_start',
      message: {
        id: meta.id,
        type: 'message',
        role: 'assistant',
        model: meta.model,
        content: [],
        stop_reason: null,
        stop_sequence: null,
        usage: { input_tokens: meta.inputTokens, output_tokens: 0 },
      },
    }),
    sseEvent('content_block_start', {
      type: 'content_block_start',
      index: 0,
      content_block: { type: 'text', text: '' },
    }),
  ];
  for (const part of splitText(echo)) {
    frames.push(
      sseEvent('content_block_delta', {
        type: 'content_block_delta',
        index: 0,
        delta: { type: 'text_delta', text: part },
      }),
    );
  }
  frames.push(
    sseEvent('content_block_stop', {
      type: 'content_block_stop',
      index: 0,
    }),
    sseEvent('message_delta', {
      type: 'message_delta',
      delta: { stop_reason: 'end_turn', stop_sequence: null },
      usage: { output_tokens: meta.outputTokens },
    }),
    sseEvent('message_stop', { type: 'message_stop' }),
  );
  return frames;
}

function chatJson(meta, echo) {
  return {
    id: meta.id,
    object: 'chat.completion',
    created: meta.created,
    model: meta.model,
    choices: [
      {
        index: 0,
        message: { role: 'assistant', content: echo },
        finish_reason: 'stop',
      },
    ],
    usage: {
      prompt_tokens: meta.inputTokens,
      completion_tokens: meta.outputTokens,
      total_tokens: meta.inputTokens + meta.outputTokens,
    },
  };
}

function chatFrames(meta, echo) {
  const base = {
    id: meta.id,
    object: 'chat.completion.chunk',
    created: meta.created,
    model: meta.model,
  };
  const frames = [
    sseData({
      ...base,
      choices: [{ index: 0, delta: { role: 'assistant' }, finish_reason: null }],
    }),
  ];
  for (const part of splitText(echo)) {
    frames.push(
      sseData({
        ...base,
        choices: [{ index: 0, delta: { content: part }, finish_reason: null }],
      }),
    );
  }
  frames.push(
    sseData({
      ...base,
      choices: [{ index: 0, delta: {}, finish_reason: 'stop' }],
    }),
  );
  if (meta.includeUsage) {
    frames.push(
      sseData({
        ...base,
        choices: [],
        usage: {
          prompt_tokens: meta.inputTokens,
          completion_tokens: meta.outputTokens,
          total_tokens: meta.inputTokens + meta.outputTokens,
        },
      }),
    );
  }
  frames.push('data: [DONE]\n\n');
  return frames;
}

function responsesMessageItem(meta, echo, status) {
  return {
    id: meta.itemId,
    type: 'message',
    status,
    role: 'assistant',
    content:
      status === 'completed'
        ? [{ type: 'output_text', text: echo, annotations: [] }]
        : [],
  };
}

function responsesOutput(meta, echo) {
  return [responsesMessageItem(meta, echo, 'completed')];
}

function responsesJson(meta, echo) {
  return {
    id: meta.id,
    object: 'response',
    created_at: meta.created,
    status: 'completed',
    model: meta.model,
    output: responsesOutput(meta, echo),
    parallel_tool_calls: true,
    usage: {
      input_tokens: meta.inputTokens,
      output_tokens: meta.outputTokens,
      total_tokens: meta.inputTokens + meta.outputTokens,
    },
  };
}

function responsesFrames(meta, echo) {
  let sequence = 0;
  const inProgressResponse = () => ({
    id: meta.id,
    object: 'response',
    created_at: meta.created,
    status: 'in_progress',
    model: meta.model,
    output: [],
    usage: null,
  });
  const frames = [
    sseEvent('response.created', {
      type: 'response.created',
      sequence_number: sequence++,
      response: inProgressResponse(),
    }),
    sseEvent('response.in_progress', {
      type: 'response.in_progress',
      sequence_number: sequence++,
      response: inProgressResponse(),
    }),
    sseEvent('response.output_item.added', {
      type: 'response.output_item.added',
      sequence_number: sequence++,
      output_index: 0,
      item: {
        id: meta.itemId,
        type: 'message',
        status: 'in_progress',
        role: 'assistant',
        content: [],
      },
    }),
    sseEvent('response.content_part.added', {
      type: 'response.content_part.added',
      sequence_number: sequence++,
      item_id: meta.itemId,
      output_index: 0,
      content_index: 0,
      part: { type: 'output_text', text: '', annotations: [] },
    }),
  ];
  for (const part of splitText(echo)) {
    frames.push(
      sseEvent('response.output_text.delta', {
        type: 'response.output_text.delta',
        sequence_number: sequence++,
        item_id: meta.itemId,
        output_index: 0,
        content_index: 0,
        delta: part,
      }),
    );
  }
  frames.push(
    sseEvent('response.output_text.done', {
      type: 'response.output_text.done',
      sequence_number: sequence++,
      item_id: meta.itemId,
      output_index: 0,
      content_index: 0,
      text: echo,
    }),
    sseEvent('response.content_part.done', {
      type: 'response.content_part.done',
      sequence_number: sequence++,
      item_id: meta.itemId,
      output_index: 0,
      content_index: 0,
      part: { type: 'output_text', text: echo, annotations: [] },
    }),
    sseEvent('response.output_item.done', {
      type: 'response.output_item.done',
      sequence_number: sequence++,
      output_index: 0,
      item: responsesMessageItem(meta, echo, 'completed'),
    }),
    sseEvent('response.completed', {
      type: 'response.completed',
      sequence_number: sequence++,
      response: responsesJson(meta, echo),
    }),
  );
  return frames;
}

function geminiJson(meta, echo) {
  return {
    candidates: [
      {
        content: { parts: [{ text: echo }], role: 'model' },
        finishReason: 'STOP',
        index: 0,
      },
    ],
    usageMetadata: {
      promptTokenCount: meta.inputTokens,
      candidatesTokenCount: meta.outputTokens,
      totalTokenCount: meta.inputTokens + meta.outputTokens,
    },
    modelVersion: meta.model,
    responseId: meta.id,
  };
}

function geminiFrames(meta, echo) {
  const textParts = splitText(echo);
  const frames = [];
  for (let index = 0; index < textParts.length - 1; index += 1) {
    frames.push(
      sseData({
        candidates: [
          {
            content: { parts: [{ text: textParts[index] }], role: 'model' },
            index: 0,
          },
        ],
      }),
    );
  }
  frames.push(
    sseData({
      candidates: [
        {
          content: {
            parts: [{ text: textParts[textParts.length - 1] }],
            role: 'model',
          },
          finishReason: 'STOP',
          index: 0,
        },
      ],
      usageMetadata: {
        promptTokenCount: meta.inputTokens,
        candidatesTokenCount: meta.outputTokens,
        totalTokenCount: meta.inputTokens + meta.outputTokens,
      },
      modelVersion: meta.model,
      responseId: meta.id,
    }),
  );
  return frames;
}

function buildJsonResponse(protocol, meta, echo) {
  switch (protocol) {
    case 'anthropic_messages':
      return anthropicJson(meta, echo);
    case 'openai_chat':
      return chatJson(meta, echo);
    case 'openai_responses':
      return responsesJson(meta, echo);
    case 'gemini_native':
      return geminiJson(meta, echo);
    default:
      return {};
  }
}

function buildSseFrames(protocol, meta, echo) {
  switch (protocol) {
    case 'anthropic_messages':
      return anthropicFrames(meta, echo);
    case 'openai_chat':
      return chatFrames(meta, echo);
    case 'openai_responses':
      return responsesFrames(meta, echo);
    case 'gemini_native':
      return geminiFrames(meta, echo);
    default:
      return [];
  }
}

function splitBufferBySize(buffer, chunkSize) {
  if (!chunkSize || chunkSize <= 0 || buffer.length <= chunkSize) return [buffer];
  const chunks = [];
  for (let offset = 0; offset < buffer.length; offset += chunkSize) {
    chunks.push(buffer.subarray(offset, offset + chunkSize));
  }
  return chunks;
}

function writeBuffer(res, buffer) {
  return new Promise((resolve, reject) => {
    res.write(buffer, (error) => (error ? reject(error) : resolve()));
  });
}

async function writeSseStream(res, frames, { sseChunkSize, dropAfterChunks }) {
  res.writeHead(200, {
    'content-type': 'text/event-stream; charset=utf-8',
    'cache-control': 'no-cache, no-transform',
    connection: 'keep-alive',
    'x-accel-buffering': 'no',
  });
  let writes = 0;
  for (const frame of frames) {
    for (const chunk of splitBufferBySize(Buffer.from(frame, 'utf8'), sseChunkSize)) {
      await writeBuffer(res, chunk);
      writes += 1;
      if (dropAfterChunks > 0 && writes >= dropAfterChunks) {
        res.destroy();
        return;
      }
    }
  }
  res.end();
}

function validateConfigPatch(patch) {
  if (patch === null || typeof patch !== 'object' || Array.isArray(patch)) {
    throw new Error('config must be a JSON object');
  }
  for (const key of Object.keys(patch)) {
    if (!CONFIG_KEYS.has(key)) {
      throw new Error(
        `unknown config key "${key}"; allowed keys: ${[...CONFIG_KEYS].join(', ')}`,
      );
    }
  }
  const next = { ...state.config };
  if ('status' in patch) {
    next.status =
      patch.status === null ? null : integerInRange(patch.status, 200, 599, 'status');
    if (
      next.status !== null &&
      ((next.status >= 300 && next.status < 400) ||
        [204, 205, 304].includes(next.status))
    ) {
      throw new Error(
        'status must be 2xx (with a response body) or 4xx/5xx',
      );
    }
  }
  if ('delayMs' in patch) {
    next.delayMs = integerInRange(patch.delayMs, 0, MAX_DELAY_MS, 'delayMs');
  }
  if ('failFirst' in patch) {
    next.failFirst = integerInRange(patch.failFirst, 0, 100000, 'failFirst');
  }
  if ('failStatus' in patch) {
    next.failStatus = integerInRange(patch.failStatus, 400, 599, 'failStatus');
  }
  if ('sseChunkSize' in patch) {
    next.sseChunkSize = integerInRange(patch.sseChunkSize, 0, 1048576, 'sseChunkSize');
  }
  if ('forceSse' in patch) {
    if (typeof patch.forceSse !== 'boolean') {
      throw new Error('forceSse must be a boolean');
    }
    next.forceSse = patch.forceSse;
  }
  if ('echoText' in patch) {
    if (patch.echoText !== null && typeof patch.echoText !== 'string') {
      throw new Error('echoText must be a string or null');
    }
    next.echoText = patch.echoText;
  }
  if ('dropAfterChunks' in patch) {
    next.dropAfterChunks = integerInRange(
      patch.dropAfterChunks,
      0,
      100000,
      'dropAfterChunks',
    );
  }
  return next;
}

function integerInRange(value, minimum, maximum, name) {
  if (!Number.isInteger(value) || value < minimum || value > maximum) {
    throw new Error(`${name} must be an integer between ${minimum} and ${maximum}`);
  }
  return value;
}

function requireMethod(req, res, method) {
  if (req.method === method) return true;
  res.setHeader('allow', method);
  sendJson(res, 405, {
    error: 'method_not_allowed',
    method: req.method,
    path: req.url,
  });
  return false;
}

async function handleControlRequest(req, res, pathname) {
  if (pathname === '/__health') {
    if (!requireMethod(req, res, 'GET')) return true;
    sendJson(res, 200, { ok: true });
    return true;
  }
  if (pathname === '/__control/reset') {
    if (!requireMethod(req, res, 'POST')) return true;
    await drainRequest(req);
    state = createState();
    sendJson(res, 200, { ok: true });
    return true;
  }
  if (pathname === '/__control/config') {
    if (!requireMethod(req, res, 'POST')) return true;
    const buffer = await readRequestBody(req, MAX_CONTROL_BODY_BYTES);
    const parsed = parseJsonBody(buffer);
    if (!parsed.ok) {
      sendJson(res, 400, {
        error: 'invalid_json',
        message: 'control config body must be valid JSON',
      });
      return true;
    }
    try {
      state.config = validateConfigPatch(parsed.value);
      if (Object.prototype.hasOwnProperty.call(parsed.value, 'failFirst')) {
        state.failServed = 0;
      }
      sendJson(res, 200, { ok: true, config: state.config });
    } catch (error) {
      sendJson(res, 400, { error: 'invalid_config', message: error.message });
    }
    return true;
  }
  if (pathname === '/__control/captures') {
    if (!requireMethod(req, res, 'GET')) return true;
    sendJson(res, 200, { captures: state.captures });
    return true;
  }
  return false;
}

function sendModelList(res) {
  sendJson(res, 200, {
    object: 'list',
    data: [
      {
        id: DEFAULT_MODEL_ID,
        object: 'model',
        created: Math.floor(Date.now() / 1000),
        owned_by: 'privacy-live-fixture',
      },
    ],
  });
}

function sendGeminiModelList(res) {
  sendJson(res, 200, {
    models: [
      {
        name: `models/${DEFAULT_MODEL_ID}`,
        displayName: 'Privacy Live Fixture',
        supportedGenerationMethods: ['generateContent', 'streamGenerateContent'],
      },
    ],
  });
}

async function handleInferenceRequest(req, res, pathname, searchParams) {
  const protocol = detectProtocol(pathname);
  if (!protocol) {
    sendJson(res, 404, { error: 'not_found', path: pathname });
    return;
  }
  if (req.method !== 'POST') {
    res.setHeader('allow', 'POST');
    sendJson(res, 405, { error: 'method_not_allowed', path: pathname });
    return;
  }

  const buffer = await readRequestBody(req, MAX_INFERENCE_BODY_BYTES);
  const parsed = parseJsonBody(buffer);
  const body =
    parsed.ok && parsed.value && typeof parsed.value === 'object' && !Array.isArray(parsed.value)
      ? parsed.value
      : {};

  if (!parsed.ok) {
    const capture = buildCapture({
      req,
      pathname,
      search: searchParams.toString() ? `?${searchParams.toString()}` : '',
      protocol,
      buffer,
      body,
      bodyParseError: parsed.error,
      isSse: false,
      streamRequested: false,
    });
    rememberCapture(capture);
    sendJson(res, 400, buildErrorBody(protocol, 400, `invalid JSON body: ${parsed.error}`));
    return;
  }

  const streamRequested = clientWantsSse(protocol, pathname, searchParams, body);
  const failing = state.failServed < state.config.failFirst;
  if (failing) state.failServed += 1;

  const forcedStatus = state.config.status;
  const errorStatus = failing
    ? state.config.failStatus
    : forcedStatus !== null && forcedStatus >= 400
      ? forcedStatus
      : null;
  const isSse =
    errorStatus === null && (streamRequested || state.config.forceSse);

  const capture = buildCapture({
    req,
    pathname,
    search: searchParams.toString() ? `?${searchParams.toString()}` : '',
    protocol,
    buffer,
    body,
    bodyParseError: null,
    isSse,
    streamRequested,
  });
  rememberCapture(capture);

  if (state.config.delayMs > 0) await sleep(state.config.delayMs);

  if (errorStatus !== null) {
    const message = failing
      ? 'fixture simulated failure (failFirst)'
      : 'fixture simulated failure (status override)';
    sendJson(res, errorStatus, buildErrorBody(protocol, errorStatus, message));
    return;
  }

  const echo =
    state.config.echoText !== null ? state.config.echoText : capture.text;
  const meta = buildResponseMeta(protocol, capture, body, echo);

  if (isSse) {
    try {
      await writeSseStream(res, buildSseFrames(protocol, meta, echo), {
        sseChunkSize: state.config.sseChunkSize,
        dropAfterChunks: state.config.dropAfterChunks,
      });
    } catch {
      if (!res.destroyed) res.destroy();
    }
    return;
  }

  sendJson(res, forcedStatus ?? 200, buildJsonResponse(protocol, meta, echo));
}

async function handleRequest(req, res) {
  let url;
  try {
    url = new URL(req.url ?? '/', `http://${LOOPBACK_HOST}`);
  } catch {
    sendJson(res, 400, { error: 'invalid_url' });
    return;
  }
  const { pathname, searchParams } = url;

  if (req.method === 'GET' && pathname === '/') {
    sendJson(res, 200, {
      ok: true,
      service: 'privacy-live-fixture',
      protocols: [
        'anthropic_messages',
        'openai_chat',
        'openai_responses',
        'gemini_native',
      ],
      controls: ['/__health', '/__control/reset', '/__control/config', '/__control/captures'],
    });
    return;
  }
  if (req.method === 'GET' && pathname === '/v1/models') {
    sendModelList(res);
    return;
  }
  if (req.method === 'GET' && pathname === '/v1beta/models') {
    sendGeminiModelList(res);
    return;
  }

  if (pathname === '/__health' || pathname.startsWith('/__control/')) {
    const handled = await handleControlRequest(req, res, pathname);
    if (handled) return;
    sendJson(res, 404, { error: 'not_found', path: pathname });
    return;
  }

  await handleInferenceRequest(req, res, pathname, searchParams);
}

function startServer(port) {
  const server = http.createServer((req, res) => {
    handleRequest(req, res).catch((error) => {
      process.stderr.write(`[privacy-live-fixture] ${error.message}\n`);
      if (res.headersSent) {
        res.destroy();
      } else {
        sendJson(res, error.statusCode ?? 500, {
          error: 'fixture_internal_error',
          message: error.message,
        });
      }
    });
  });

  server.on('clientError', (error, socket) => {
    process.stderr.write(`[privacy-live-fixture] client error: ${error.message}\n`);
    socket.destroy();
  });

  server.on('error', (error) => {
    process.stderr.write(`[privacy-live-fixture] server error: ${error.message}\n`);
    process.exitCode = 1;
  });

  server.listen(port, LOOPBACK_HOST, () => {
    const address = server.address();
    const boundPort = typeof address === 'object' && address ? address.port : port;
    process.stdout.write(`LISTENING ${boundPort}\n`);
  });

  const shutdown = () => {
    server.close(() => process.exit(0));
    setTimeout(() => process.exit(0), 2000).unref();
  };
  process.on('SIGINT', shutdown);
  process.on('SIGTERM', shutdown);
  return server;
}

let options;
try {
  options = parseArgs(process.argv.slice(2));
} catch (error) {
  process.stderr.write(`[privacy-live-fixture] ${error.message}\n`);
  process.exit(2);
}
startServer(options.port);