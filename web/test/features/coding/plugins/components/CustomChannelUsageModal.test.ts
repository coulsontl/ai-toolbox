import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const readSource = (relativePath: string) =>
  readFileSync(new URL(relativePath, import.meta.url), 'utf8');

const modalSource = readSource(
  '../../../../../features/coding/plugins/components/CustomChannelUsageModal.tsx',
);

test('switching usage mode or template clears stale detect and test results', () => {
  assert.match(
    modalSource,
    /const nextMode = value === 'path' \? 'path' : 'builtin';[\s\S]*?setMode\(nextMode\);[\s\S]*?setDetectResult\(null\);[\s\S]*?setTestResult\(null\);/,
  );
  assert.match(
    modalSource,
    /if \(value !== templateId\) \{[\s\S]*?setTemplateId\(value\);[\s\S]*?setDetectResult\(null\);[\s\S]*?setTestResult\(null\);/,
  );
});

test('path header rows round-trip masked values unchanged for backend preservation', () => {
  assert.match(
    modalSource,
    /Object\.entries\(usage\?\.pathConfig\?\.headers \?\? \{\}\)/,
  );
  assert.match(modalSource, /headers\[name\] = value;/);
});
