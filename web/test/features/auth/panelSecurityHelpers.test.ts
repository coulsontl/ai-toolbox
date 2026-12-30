import assert from 'node:assert/strict';
import test from 'node:test';

import {
  PANEL_ENTRY_MAX_LENGTH,
  PANEL_ENTRY_MIN_LENGTH,
  PANEL_ENTRY_PATTERN,
  PANEL_ENTRY_RESERVED_PATHS,
  addIpWhitelistRule,
  buildPanelEntryPreviewUrl,
  generateRandomPanelEntryPath,
  normalizePanelEntryPath,
  removeIpWhitelistRule,
  validatePanelEntryPath,
} from '../../../features/auth/panelSecurityHelpers.ts';

test('normalizePanelEntryPath trims and strips leading/trailing slashes', () => {
  assert.equal(normalizePanelEntryPath('  panel-entry_01  '), 'panel-entry_01');
  assert.equal(normalizePanelEntryPath('/panel-entry_01/'), 'panel-entry_01');
  assert.equal(normalizePanelEntryPath('///panel-entry_01///'), 'panel-entry_01');
  assert.equal(normalizePanelEntryPath('   '), '');
  assert.equal(normalizePanelEntryPath('///'), '');
});

test('validatePanelEntryPath reports empty, format and reserved failures', () => {
  assert.equal(validatePanelEntryPath(''), 'empty');
  assert.equal(validatePanelEntryPath('   '), 'empty');
  assert.equal(validatePanelEntryPath('///'), 'empty');

  assert.equal(validatePanelEntryPath('abcde'), 'invalid_format');
  assert.equal(validatePanelEntryPath('a'.repeat(PANEL_ENTRY_MAX_LENGTH + 1)), 'invalid_format');
  assert.equal(validatePanelEntryPath('has space'), 'invalid_format');
  assert.equal(validatePanelEntryPath('has/slash'), 'invalid_format');
  assert.equal(validatePanelEntryPath('has.dot'), 'invalid_format');

  assert.equal(validatePanelEntryPath('a'.repeat(PANEL_ENTRY_MIN_LENGTH)), null);
  assert.equal(validatePanelEntryPath('a'.repeat(PANEL_ENTRY_MAX_LENGTH)), null);
  assert.equal(validatePanelEntryPath('Panel-Entry_01'), null);
  assert.equal(validatePanelEntryPath('/Panel-Entry_01/'), null);
});

test('validatePanelEntryPath rejects every reserved path case-insensitively', () => {
  assert.ok(PANEL_ENTRY_RESERVED_PATHS.includes('api'));
  assert.ok(PANEL_ENTRY_RESERVED_PATHS.includes('claude-desktop'));
  for (const reserved of PANEL_ENTRY_RESERVED_PATHS) {
    assert.equal(validatePanelEntryPath(reserved), 'reserved', reserved);
    assert.equal(validatePanelEntryPath(reserved.toUpperCase()), 'reserved', reserved);
    assert.equal(validatePanelEntryPath(`/${reserved}/`), 'reserved', reserved);
  }
});

test('generateRandomPanelEntryPath returns valid random paths of the requested length', () => {
  const defaultPath = generateRandomPanelEntryPath();
  assert.equal(defaultPath.length, 16);
  assert.match(defaultPath, PANEL_ENTRY_PATTERN);

  for (const length of [PANEL_ENTRY_MIN_LENGTH, 8, 24, PANEL_ENTRY_MAX_LENGTH]) {
    const generated = generateRandomPanelEntryPath(length);
    assert.equal(generated.length, length);
    assert.match(generated, PANEL_ENTRY_PATTERN);
  }

  const generatedSet = new Set(
    Array.from({ length: 20 }, () => generateRandomPanelEntryPath()),
  );
  assert.ok(generatedSet.size > 1, 'random paths should not all be identical');
});

test('addIpWhitelistRule trims input, drops blanks and ignores duplicate CIDRs', () => {
  const initial: Array<{ cidr: string; remark?: string }> = [];
  const withFirst = addIpWhitelistRule(initial, '  192.168.1.0/24  ', '  LAN  ');
  assert.deepEqual(withFirst, [{ cidr: '192.168.1.0/24', remark: 'LAN' }]);
  assert.equal(initial.length, 0, 'input array must not be mutated');

  const withoutRemark = addIpWhitelistRule(withFirst, '10.0.0.5', '   ');
  assert.deepEqual(withoutRemark, [
    { cidr: '192.168.1.0/24', remark: 'LAN' },
    { cidr: '10.0.0.5' },
  ]);

  const duplicate = addIpWhitelistRule(withoutRemark, ' 192.168.1.0/24 ', 'dup');
  assert.deepEqual(duplicate, withoutRemark);

  const duplicateCaseInsensitive = addIpWhitelistRule(
    [{ cidr: 'FE80::/10' }],
    'fe80::/10',
    'dup',
  );
  assert.deepEqual(duplicateCaseInsensitive, [{ cidr: 'FE80::/10' }]);

  const blank = addIpWhitelistRule(withoutRemark, '   ', 'blank');
  assert.deepEqual(blank, withoutRemark);
  assert.notEqual(blank, withoutRemark, 'returns a fresh array even when unchanged');
});

test('removeIpWhitelistRule removes matching CIDR case-insensitively without mutating input', () => {
  const rules = [
    { cidr: '192.168.1.0/24', remark: 'LAN' },
    { cidr: 'FE80::/10' },
    { cidr: '10.0.0.5' },
  ];
  const removed = removeIpWhitelistRule(rules, ' fe80::/10 ');
  assert.deepEqual(removed, [
    { cidr: '192.168.1.0/24', remark: 'LAN' },
    { cidr: '10.0.0.5' },
  ]);
  assert.equal(rules.length, 3, 'input array must not be mutated');

  assert.deepEqual(removeIpWhitelistRule(rules, '172.16.0.1'), rules);
});

test('buildPanelEntryPreviewUrl joins origin and normalized entry path', () => {
  assert.equal(
    buildPanelEntryPreviewUrl('http://192.168.31.3:37123', 'panel-entry_01'),
    'http://192.168.31.3:37123/panel-entry_01',
  );
  assert.equal(
    buildPanelEntryPreviewUrl('https://panel.example.com///', '/panel-entry_01/'),
    'https://panel.example.com/panel-entry_01',
  );
  assert.equal(buildPanelEntryPreviewUrl('', 'panel-entry_01'), '');
  assert.equal(buildPanelEntryPreviewUrl('http://192.168.31.3:37123', '   '), '');
  assert.equal(buildPanelEntryPreviewUrl('   ', 'panel-entry_01'), '');
});
