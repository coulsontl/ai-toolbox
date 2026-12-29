import assert from 'node:assert/strict';
import test from 'node:test';

import {
  DEFAULT_UI_ZOOM,
  MAX_UI_ZOOM,
  MIN_UI_ZOOM,
  UI_ZOOM_OPTIONS,
  getUiZoomSelectValues,
  normalizeUiZoom,
  resolveCssToPhysicalScale,
  resolveMacDragBarHeight,
} from '../../utils/uiZoom.ts';

test('normalizeUiZoom accepts in-range values and rounds decimals', () => {
  assert.equal(DEFAULT_UI_ZOOM, 100);
  assert.equal(MIN_UI_ZOOM, 80);
  assert.equal(MAX_UI_ZOOM, 150);
  assert.equal(normalizeUiZoom(80), 80);
  assert.equal(normalizeUiZoom(100), 100);
  assert.equal(normalizeUiZoom(125), 125);
  assert.equal(normalizeUiZoom(150), 150);
  assert.equal(normalizeUiZoom(112.4), 112);
  assert.equal(normalizeUiZoom(112.5), 113);
  assert.equal(normalizeUiZoom(112.6), 113);
});

test('normalizeUiZoom clamps out-of-range values to the supported bounds', () => {
  assert.equal(normalizeUiZoom(10), MIN_UI_ZOOM);
  assert.equal(normalizeUiZoom(79.4), MIN_UI_ZOOM);
  assert.equal(normalizeUiZoom(151), MAX_UI_ZOOM);
  assert.equal(normalizeUiZoom(999), MAX_UI_ZOOM);
});

test('normalizeUiZoom falls back to the default for non-positive or non-finite input', () => {
  assert.equal(normalizeUiZoom(0), DEFAULT_UI_ZOOM);
  assert.equal(normalizeUiZoom(-50), DEFAULT_UI_ZOOM);
  assert.equal(normalizeUiZoom(Number.NaN), DEFAULT_UI_ZOOM);
  assert.equal(normalizeUiZoom(Number.POSITIVE_INFINITY), DEFAULT_UI_ZOOM);
  assert.equal(normalizeUiZoom(Number.NEGATIVE_INFINITY), DEFAULT_UI_ZOOM);
  assert.equal(normalizeUiZoom(undefined), DEFAULT_UI_ZOOM);
  assert.equal(normalizeUiZoom(null), DEFAULT_UI_ZOOM);
  assert.equal(normalizeUiZoom('120'), DEFAULT_UI_ZOOM);
});

test('UI_ZOOM_OPTIONS exposes 5% step presets from 80% to 150%', () => {
  assert.deepEqual(
    [...UI_ZOOM_OPTIONS],
    [80, 85, 90, 95, 100, 105, 110, 115, 120, 125, 130, 135, 140, 145, 150],
  );
  assert.equal(UI_ZOOM_OPTIONS.length, 15);
  assert.ok(UI_ZOOM_OPTIONS.includes(105));
  assert.ok(UI_ZOOM_OPTIONS.includes(145));
});

test('getUiZoomSelectValues returns the preset list when the current value is a preset', () => {
  assert.deepEqual(getUiZoomSelectValues(100), [...UI_ZOOM_OPTIONS]);
  assert.deepEqual(getUiZoomSelectValues(80), [...UI_ZOOM_OPTIONS]);
  assert.deepEqual(getUiZoomSelectValues(105), [...UI_ZOOM_OPTIONS]);
  assert.deepEqual(getUiZoomSelectValues(145), [...UI_ZOOM_OPTIONS]);
  assert.deepEqual(getUiZoomSelectValues(150), [...UI_ZOOM_OPTIONS]);
  // Out-of-range values normalize onto the preset bounds.
  assert.deepEqual(getUiZoomSelectValues(10), [...UI_ZOOM_OPTIONS]);
  assert.deepEqual(getUiZoomSelectValues(200), [...UI_ZOOM_OPTIONS]);
});

test('getUiZoomSelectValues inserts a non-preset current value in ascending order', () => {
  assert.deepEqual(getUiZoomSelectValues(103), [
    80, 85, 90, 95, 100, 103, 105, 110, 115, 120, 125, 130, 135, 140, 145, 150,
  ]);
  assert.deepEqual(getUiZoomSelectValues(83), [
    80, 83, 85, 90, 95, 100, 105, 110, 115, 120, 125, 130, 135, 140, 145, 150,
  ]);
  assert.deepEqual(getUiZoomSelectValues(147), [
    80, 85, 90, 95, 100, 105, 110, 115, 120, 125, 130, 135, 140, 145, 147, 150,
  ]);
  assert.deepEqual(getUiZoomSelectValues(87.6), [
    80, 85, 88, 90, 95, 100, 105, 110, 115, 120, 125, 130, 135, 140, 145, 150,
  ]);
});

test('resolveMacDragBarHeight keeps the drag bar at 28 physical pixels across zoom levels', () => {
  assert.equal(resolveMacDragBarHeight(80), 35);
  assert.equal(resolveMacDragBarHeight(100), 28);
  assert.equal(resolveMacDragBarHeight(125), 23);
  assert.equal(resolveMacDragBarHeight(150), 19);
  assert.equal(resolveMacDragBarHeight(120, 30), 25);
  assert.equal(resolveMacDragBarHeight(Number.NaN), 28);
});

test('resolveCssToPhysicalScale trusts devicePixelRatio on Windows (WebView2 already includes zoom)', () => {
  assert.equal(resolveCssToPhysicalScale(1, 125, 'windows'), 1);
  assert.equal(resolveCssToPhysicalScale(1.25, 150, 'windows'), 1.25);
  assert.equal(resolveCssToPhysicalScale(2, 80, 'windows'), 2);
});

test('resolveCssToPhysicalScale multiplies by uiZoom on macOS and Linux', () => {
  assert.equal(resolveCssToPhysicalScale(2, 125, 'macos'), 2.5);
  assert.equal(resolveCssToPhysicalScale(1, 80, 'linux'), 0.8);
  assert.equal(resolveCssToPhysicalScale(1.5, 100, 'macos'), 1.5);
  assert.equal(resolveCssToPhysicalScale(1, 150, 'linux'), 1.5);
  // Invalid zoom normalizes to 100 before scaling.
  assert.equal(resolveCssToPhysicalScale(2, 0, 'macos'), 2);
});

test('resolveCssToPhysicalScale passes invalid devicePixelRatio through for downstream rejection', () => {
  assert.equal(resolveCssToPhysicalScale(0, 125, 'windows'), 0);
  assert.equal(resolveCssToPhysicalScale(-1, 125, 'macos'), -1);
  assert.equal(
    resolveCssToPhysicalScale(Number.POSITIVE_INFINITY, 125, 'linux'),
    Number.POSITIVE_INFINITY,
  );
  assert.ok(Number.isNaN(resolveCssToPhysicalScale(Number.NaN, 125, 'macos')));
});
