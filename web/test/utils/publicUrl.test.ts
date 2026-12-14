import assert from 'node:assert/strict';
import test from 'node:test';

import {
  applyPublicUrl,
  isLocalServiceUrl,
  normalizePublicUrl,
  resolveGatewayDisplayOrigin,
} from '../../utils/publicUrl.ts';

test('normalizePublicUrl trims whitespace and trailing slashes', () => {
  assert.equal(normalizePublicUrl(' https://box.example.com/// '), 'https://box.example.com');
  assert.equal(normalizePublicUrl(''), '');
  assert.equal(normalizePublicUrl(null), '');
});

test('isLocalServiceUrl detects localhost, loopback, wildcard and relative paths', () => {
  assert.equal(isLocalServiceUrl('http://localhost:8080/v1'), true);
  assert.equal(isLocalServiceUrl('http://127.0.0.1:3000'), true);
  assert.equal(isLocalServiceUrl('http://0.0.0.0:8787/plugin/model-router'), true);
  assert.equal(isLocalServiceUrl('http://[::1]:4000'), true);
  assert.equal(isLocalServiceUrl('/plugin/model-router'), true);
  assert.equal(isLocalServiceUrl('https://api.openai.com/v1'), false);
});

test('applyPublicUrl rewrites local origins and keeps path, query and hash', () => {
  assert.equal(
    applyPublicUrl('http://127.0.0.1:8787/plugin/model-router/v1?x=1#top', 'https://box.example.com/'),
    'https://box.example.com/plugin/model-router/v1?x=1#top',
  );
  assert.equal(
    applyPublicUrl('/plugin/model-router', 'https://box.example.com/ai-toolbox'),
    'https://box.example.com/ai-toolbox/plugin/model-router',
  );
});

test('applyPublicUrl leaves external URLs and empty inputs unchanged', () => {
  assert.equal(
    applyPublicUrl('https://api.example.com/v1', 'https://box.example.com'),
    'https://api.example.com/v1',
  );
  assert.equal(applyPublicUrl('http://localhost:8787/x', ''), 'http://localhost:8787/x');
  assert.equal(applyPublicUrl('', 'https://box.example.com'), '');
});

test('resolveGatewayDisplayOrigin prefers base_url and falls back to listen host/port', () => {
  assert.equal(
    resolveGatewayDisplayOrigin({ base_url: 'http://localhost:8787' }, 'https://box.example.com'),
    'https://box.example.com',
  );
  assert.equal(
    resolveGatewayDisplayOrigin({ listen_host: '0.0.0.0', listen_port: 8787 }, 'https://box.example.com'),
    'https://box.example.com',
  );
  assert.equal(resolveGatewayDisplayOrigin({}, 'https://box.example.com'), '');
});
