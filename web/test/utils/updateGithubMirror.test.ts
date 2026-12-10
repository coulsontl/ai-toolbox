import assert from 'node:assert/strict';
import test from 'node:test';

import {
  UPDATE_GITHUB_MIRROR_CUSTOM_VALUE,
  UPDATE_GITHUB_MIRROR_PRESETS,
  normalizeUpdateGithubMirror,
  resolveUpdateMirrorSelectValue,
} from '../../utils/updateGithubMirror.ts';

test('normalizeUpdateGithubMirror accepts empty, bare host, https base, and templates', () => {
  assert.deepEqual(normalizeUpdateGithubMirror(''), { ok: true, value: '' });
  assert.deepEqual(normalizeUpdateGithubMirror('   '), { ok: true, value: '' });
  assert.deepEqual(normalizeUpdateGithubMirror('gh-proxy.com'), {
    ok: true,
    value: 'https://gh-proxy.com',
  });
  assert.deepEqual(normalizeUpdateGithubMirror('https://gh-proxy.org///'), {
    ok: true,
    value: 'https://gh-proxy.org',
  });
  assert.deepEqual(normalizeUpdateGithubMirror('https://mirror.example/proxy?url='), {
    ok: true,
    value: 'https://mirror.example/proxy?url=',
  });
  assert.deepEqual(normalizeUpdateGithubMirror('https://mirror.example/get/{url}'), {
    ok: true,
    value: 'https://mirror.example/get/{url}',
  });
  assert.deepEqual(normalizeUpdateGithubMirror('https://mirror.example/get?u={encodedUrl}'), {
    ok: true,
    value: 'https://mirror.example/get?u={encodedUrl}',
  });
});

test('normalizeUpdateGithubMirror rejects non-https schemes and malformed URLs', () => {
  assert.deepEqual(normalizeUpdateGithubMirror('http://gh-proxy.com'), {
    ok: false,
    error: 'insecureProtocol',
  });
  assert.deepEqual(normalizeUpdateGithubMirror('ftp://gh-proxy.com'), {
    ok: false,
    error: 'insecureProtocol',
  });
  assert.deepEqual(normalizeUpdateGithubMirror('https://'), {
    ok: false,
    error: 'invalidUrl',
  });
  assert.deepEqual(normalizeUpdateGithubMirror('not a valid url'), {
    ok: false,
    error: 'invalidUrl',
  });
});

test('resolveUpdateMirrorSelectValue maps empty, preset, and custom values consistently', () => {
  assert.equal(resolveUpdateMirrorSelectValue(''), '');
  assert.equal(resolveUpdateMirrorSelectValue('   '), '');

  for (const preset of UPDATE_GITHUB_MIRROR_PRESETS) {
    assert.equal(resolveUpdateMirrorSelectValue(preset.value), preset.value);
    assert.equal(resolveUpdateMirrorSelectValue(`${preset.value}/`), preset.value);
  }

  assert.equal(
    resolveUpdateMirrorSelectValue('https://custom.mirror.example'),
    UPDATE_GITHUB_MIRROR_CUSTOM_VALUE,
  );
  assert.equal(
    resolveUpdateMirrorSelectValue('https://custom.mirror.example/?url='),
    UPDATE_GITHUB_MIRROR_CUSTOM_VALUE,
  );
});
