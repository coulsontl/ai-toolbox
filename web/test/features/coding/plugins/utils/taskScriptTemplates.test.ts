/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type { PluginTaskScript } from '../../../../../services/pluginsApi.ts';
import {
  createBlankTaskScript,
  createLoginCheckinTemplate,
  createWebWatchTemplate,
  parseScriptDomainsInput,
  serializeTaskScriptHeader,
} from '../../../../../features/coding/plugins/utils/taskScriptTemplates.ts';

const readHeader = (raw: string): Record<string, unknown> => {
  const match = raw.match(/^\/\* @ai-toolbox-task-plugin\n([\s\S]*?)\n\*\//);
  assert.ok(match, 'serialized text must start with the task plugin header');
  return JSON.parse(match[1]) as Record<string, unknown>;
};

test('login template declares a conditional form, inline action and both entry points', () => {
  const template = createLoginCheckinTemplate();
  assert.equal(template.declaresNotify, true);
  assert.equal(template.declaresCaptcha, false);
  assert.deepEqual(template.domains, ['httpbin.org']);
  assert.ok(template.fields?.some((field) => field.key === 'loginMode' && field.type === 'segmented'));
  assert.ok(template.fields?.some((field) => field.key === 'password' && field.secret));
  assert.ok(template.fields?.some((field) => field.when?.equals === 'sms'));
  assert.ok(template.actions?.some((action) => action.placement === 'inline'));
  assert.match(template.scriptBody ?? '', /export async function onSchedule/);
  assert.match(template.scriptBody ?? '', /export async function onAction/);
});

test('web watch template uses http, sha256, storage and notification helpers', () => {
  const template = createWebWatchTemplate();
  assert.equal(template.declaresCaptcha, false);
  assert.equal(template.defaultSchedule?.kind, 'cron');
  assert.ok(template.actions?.some((action) => action.id === 'reset_hash'));
  assert.match(template.scriptBody ?? '', /ctx\.http\.getText/);
  assert.match(template.scriptBody ?? '', /ctx\.crypto\.sha256/);
  assert.match(template.scriptBody ?? '', /ctx\.storage\.set/);
  assert.match(template.scriptBody ?? '', /ctx\.notify\.send/);
});

test('serializeTaskScriptHeader produces the backend header shape and preserves the body', () => {
  const script: PluginTaskScript = {
    ...createBlankTaskScript(),
    id: 'demo-script',
    name: 'Demo',
    description: 'Demo description',
    version: '1.2.3',
    domains: ['api.example.com'],
    declaresNotify: true,
    declaresCaptcha: true,
    defaultSchedule: { kind: 'interval', minutes: 30 },
    defaultTimeoutSecs: 45,
    scriptBody: '\nrun();\n',
  };
  const raw = serializeTaskScriptHeader(script);
  assert.ok(raw.startsWith('/* @ai-toolbox-task-plugin\n'));
  assert.ok(raw.endsWith('\n\nrun();\n'));

  const header = readHeader(raw);
  assert.equal(header.id, 'demo-script');
  assert.equal(header.name, 'Demo');
  assert.equal(header.version, '1.2.3');
  assert.equal(header.defaultTimeoutSecs, 45);
  assert.deepEqual(header.defaultSchedule, { kind: 'interval', minutes: 30 });
  assert.deepEqual(header.permissions, {
    domains: ['api.example.com'],
    notify: true,
    captcha: true,
  });
});

test('serializeTaskScriptHeader fills defaults for omitted optional fields', () => {
  const raw = serializeTaskScriptHeader({
    id: 'demo',
    name: 'Demo',
  });
  const header = readHeader(raw);
  assert.equal(header.version, '0.1.0');
  assert.equal(header.defaultTimeoutSecs, 60);
  assert.deepEqual(header.defaultSchedule, { kind: 'cron', expr: '0 9 * * *' });
  assert.deepEqual(header.permissions, {
    domains: [],
    notify: false,
    captcha: false,
  });
  assert.deepEqual(header.fields, []);
  assert.deepEqual(header.actions, []);
  assert.deepEqual(header.statusFields, []);
});

test('serialized header keeps a cron expression that contains a comment terminator', () => {
  const raw = serializeTaskScriptHeader(createWebWatchTemplate());
  assert.match(raw, /"expr": "\*\/30 \* \* \* \*"/);
  const header = readHeader(raw);
  assert.deepEqual(header.defaultSchedule, { kind: 'cron', expr: '*/30 * * * *' });
});

test('parseScriptDomainsInput splits commas, Chinese commas and newlines then dedupes', () => {
  assert.deepEqual(
    parseScriptDomainsInput('api.example.com, *.Example.com\napi.example.com，\r\n cdn.test.io '),
    ['api.example.com', '*.example.com', 'cdn.test.io'],
  );
  assert.deepEqual(parseScriptDomainsInput('   '), []);
  assert.deepEqual(parseScriptDomainsInput('*'), ['*']);
});

test('blank starter is a valid slug with an immediately runnable body', () => {
  const blank = createBlankTaskScript();
  assert.match(blank.id, /^task-[a-z0-9]+$/);
  assert.equal(blank.declaresCaptcha, false);
  assert.equal(blank.fields?.length, 0);
  assert.match(blank.scriptBody ?? '', /onSchedule/);
});
