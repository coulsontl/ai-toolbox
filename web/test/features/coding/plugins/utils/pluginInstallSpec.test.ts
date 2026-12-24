/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  detectPluginInstallSourceType,
  normalizePluginInstallSpec,
} from '../../../../../features/coding/plugins/utils/pluginInstallSpec.ts';

test('normalizePluginInstallSpec only trims npm and local specs', () => {
  assert.equal(
    normalizePluginInstallSpec('npm', '  @scope/plugin@1.2.0  '),
    '@scope/plugin@1.2.0',
  );
  assert.equal(normalizePluginInstallSpec('npm', 'owner/repo'), 'owner/repo');
  assert.equal(
    normalizePluginInstallSpec('local', '  ./plugins/my-plugin  '),
    './plugins/my-plugin',
  );
  assert.equal(
    normalizePluginInstallSpec('local', 'C:\\plugins\\my-plugin'),
    'C:\\plugins\\my-plugin',
  );
});

test('normalizePluginInstallSpec adds the github shorthand prefix to bare repo specs', () => {
  assert.equal(
    normalizePluginInstallSpec('github', '  owner/repo  '),
    'github:owner/repo',
  );
  assert.equal(
    normalizePluginInstallSpec('github', 'owner/repo#main'),
    'github:owner/repo#main',
  );
  assert.equal(
    normalizePluginInstallSpec('github', 'owner/repo#main:plugins/foo'),
    'github:owner/repo#main:plugins/foo',
  );
  assert.equal(
    normalizePluginInstallSpec('github', 'owner/repo#:plugins/foo'),
    'github:owner/repo#:plugins/foo',
  );
});

test('normalizePluginInstallSpec keeps explicit source schemes unchanged', () => {
  const explicitSpecs = [
    'github:owner/repo#main:plugins/foo',
    'gitlab:group/repo#main:plugins/foo',
    'bitbucket:owner/repo#main:plugins/foo',
    'git+https://host/repo.git#main:plugins/foo',
    'git+http://10.0.0.10:3101/group/repo.git#main:modelscope',
    'git+ssh://git@github.com/owner/repo.git#main:plugins/foo',
    'git://git.example.com/owner/repo.git#main',
    'https://github.com/owner/repo#main:plugins/foo',
    'http://git.example.com/owner/repo.git#main:foo',
    'GITHUB:owner/repo#main:plugins/foo',
    '  git+https://host/repo.git#main:sub  ',
  ];
  for (const spec of explicitSpecs) {
    assert.equal(
      normalizePluginInstallSpec('github', spec),
      spec.trim(),
      `expected ${spec} to pass through trimmed`,
    );
  }
});

test('normalizePluginInstallSpec returns an empty string for blank input', () => {
  assert.equal(normalizePluginInstallSpec('npm', ''), '');
  assert.equal(normalizePluginInstallSpec('npm', '   '), '');
  assert.equal(normalizePluginInstallSpec('github', '   '), '');
  assert.equal(normalizePluginInstallSpec('local', '\t\n'), '');
});

test('detectPluginInstallSourceType maps git schemes, local paths and npm names', () => {
  assert.equal(detectPluginInstallSourceType(''), 'npm');
  assert.equal(detectPluginInstallSourceType('   '), 'npm');
  assert.equal(detectPluginInstallSourceType('@scope/plugin'), 'npm');
  assert.equal(detectPluginInstallSourceType('owner/repo'), 'npm');

  for (const gitSpec of [
    'github:owner/repo',
    'github:owner/repo#main:plugins/foo',
    'gitlab:owner/repo',
    'bitbucket:owner/repo',
    'git+https://host/repo.git#main:plugins/foo',
    'git+http://10.0.0.10:3101/group/repo.git#main:modelscope',
    'git+ssh://git@github.com/owner/repo.git',
    'git://git.example.com/owner/repo.git',
    'https://github.com/owner/repo',
    'http://git.example.com/owner/repo.git',
  ]) {
    assert.equal(
      detectPluginInstallSourceType(gitSpec),
      'github',
      `expected ${gitSpec} to select the Git / GitHub segment`,
    );
  }

  for (const localSpec of [
    './plugin',
    '../plugin',
    '/opt/plugins/my-plugin',
    '\\plugins\\my-plugin',
    '~/plugins/my-plugin',
    'C:\\plugins\\my-plugin',
    'C:/plugins/my-plugin',
    'file:///opt/plugins/my-plugin',
    'my-plugin.middleware.js',
    'my-plugin.middleware.mjs',
    'path/to/my-plugin.middleware.cjs',
    'path/to/handler.hooks.js',
    'path/to/my.agent.mjs',
    'relative/handler.js',
  ]) {
    assert.equal(
      detectPluginInstallSourceType(localSpec),
      'local',
      `expected ${localSpec} to select the Local segment`,
    );
  }
});
