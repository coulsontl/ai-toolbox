import assert from 'node:assert/strict';
import test from 'node:test';

import {
  SETTINGS_SECTIONS,
  getVisibleSettingsSections,
  isSettingsSection,
  resolveSettingsSection,
} from '../../../../features/settings/utils/settingsSections.ts';

test('SETTINGS_SECTIONS keeps security between general and modules', () => {
  assert.deepEqual(SETTINGS_SECTIONS, [
    'general',
    'security',
    'modules',
    'agent',
    'network',
    'data',
    'about',
  ]);
  assert.equal(SETTINGS_SECTIONS.indexOf('security'), SETTINGS_SECTIONS.indexOf('general') + 1);
  assert.equal(SETTINGS_SECTIONS.indexOf('security'), SETTINGS_SECTIONS.indexOf('modules') - 1);
});

test('getVisibleSettingsSections returns every section in server mode', () => {
  const serverSections = getVisibleSettingsSections('server');
  assert.deepEqual(serverSections, [
    'general',
    'security',
    'modules',
    'agent',
    'network',
    'data',
    'about',
  ]);
  assert.equal(
    serverSections.indexOf('security'),
    serverSections.indexOf('general') + 1,
  );
  assert.equal(
    serverSections.indexOf('security'),
    serverSections.indexOf('modules') - 1,
  );
});

test('getVisibleSettingsSections excludes security outside server mode', () => {
  const desktopSections = getVisibleSettingsSections('desktop');
  assert.deepEqual(desktopSections, ['general', 'modules', 'agent', 'network', 'data', 'about']);
  assert.ok(!desktopSections.includes('security'));

  // Unknown runtime values are treated as non-server (desktop fallback).
  assert.ok(!getVisibleSettingsSections('unknown').includes('security'));
});

test('isSettingsSection accepts known sections and rejects everything else', () => {
  for (const section of SETTINGS_SECTIONS) {
    assert.equal(isSettingsSection(section), true);
  }
  assert.equal(isSettingsSection('security'), true);
  assert.equal(isSettingsSection('gateway'), false);
  assert.equal(isSettingsSection('unknown'), false);
  assert.equal(isSettingsSection(''), false);
  assert.equal(isSettingsSection(null), false);
  assert.equal(isSettingsSection(undefined), false);
});

test('resolveSettingsSection returns security in server mode', () => {
  assert.equal(resolveSettingsSection('security', 'server'), 'security');
  assert.equal(resolveSettingsSection('general', 'server'), 'general');
  assert.equal(resolveSettingsSection('modules', 'server'), 'modules');
  assert.equal(resolveSettingsSection('agent', 'server'), 'agent');
  assert.equal(resolveSettingsSection('network', 'server'), 'network');
  assert.equal(resolveSettingsSection('data', 'server'), 'data');
  assert.equal(resolveSettingsSection('about', 'server'), 'about');
});

test('resolveSettingsSection falls back to general for hidden or invalid sections', () => {
  // Desktop deep link to `?section=security` must land on general.
  assert.equal(resolveSettingsSection('security', 'desktop'), 'general');
  assert.equal(resolveSettingsSection('security', 'unknown'), 'general');

  // Valid sections outside security stay reachable in desktop mode.
  assert.equal(resolveSettingsSection('general', 'desktop'), 'general');
  assert.equal(resolveSettingsSection('modules', 'desktop'), 'modules');
  assert.equal(resolveSettingsSection('about', 'desktop'), 'about');

  // Invalid / empty / missing values always fall back to general.
  assert.equal(resolveSettingsSection('gateway', 'server'), 'general');
  assert.equal(resolveSettingsSection('gateway', 'desktop'), 'general');
  assert.equal(resolveSettingsSection('', 'server'), 'general');
  assert.equal(resolveSettingsSection('', 'desktop'), 'general');
  assert.equal(resolveSettingsSection(null, 'server'), 'general');
  assert.equal(resolveSettingsSection(undefined, 'server'), 'general');
  assert.equal(resolveSettingsSection(null, 'desktop'), 'general');
  assert.equal(resolveSettingsSection(undefined, 'desktop'), 'general');
});
