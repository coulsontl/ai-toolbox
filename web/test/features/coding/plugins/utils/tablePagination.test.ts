/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  DEFAULT_PLUGIN_TABLE_PAGE_SIZE,
  PLUGIN_TABLE_PAGE_SIZE_OPTIONS,
  normalizePluginTablePageSize,
  paginateItems,
} from '../../../../../features/coding/plugins/utils/tablePagination.ts';

test('shared page size options and default match the AxonHub tiers', () => {
  assert.deepEqual([...PLUGIN_TABLE_PAGE_SIZE_OPTIONS], [10, 20, 30, 40, 50, 100]);
  assert.equal(DEFAULT_PLUGIN_TABLE_PAGE_SIZE, 50);
});

test('normalizePluginTablePageSize accepts every valid numeric tier', () => {
  for (const size of [10, 20, 30, 40, 50, 100]) {
    assert.equal(normalizePluginTablePageSize(size), size);
  }
});

test('normalizePluginTablePageSize accepts numeric strings from localStorage', () => {
  assert.equal(normalizePluginTablePageSize('10'), 10);
  assert.equal(normalizePluginTablePageSize('20'), 20);
  assert.equal(normalizePluginTablePageSize('30'), 30);
  assert.equal(normalizePluginTablePageSize('40'), 40);
  assert.equal(normalizePluginTablePageSize('50'), 50);
  assert.equal(normalizePluginTablePageSize('100'), 100);
  assert.equal(normalizePluginTablePageSize(' 20 '), 20);
});

test('normalizePluginTablePageSize falls back to 50 for invalid or missing values', () => {
  assert.equal(normalizePluginTablePageSize(undefined), 50);
  assert.equal(normalizePluginTablePageSize(null), 50);
  assert.equal(normalizePluginTablePageSize(''), 50);
  assert.equal(normalizePluginTablePageSize('   '), 50);
  assert.equal(normalizePluginTablePageSize('abc'), 50);
  assert.equal(normalizePluginTablePageSize('15'), 50);
  assert.equal(normalizePluginTablePageSize('20.5'), 50);
  assert.equal(normalizePluginTablePageSize(0), 50);
  assert.equal(normalizePluginTablePageSize(-10), 50);
  assert.equal(normalizePluginTablePageSize(999), 50);
  assert.equal(normalizePluginTablePageSize(25), 50);
  assert.equal(normalizePluginTablePageSize(Number.NaN), 50);
  assert.equal(normalizePluginTablePageSize(Number.POSITIVE_INFINITY), 50);
  assert.equal(normalizePluginTablePageSize(true), 50);
  assert.equal(normalizePluginTablePageSize({}), 50);
});

test('paginateItems returns an empty single page for an empty list', () => {
  assert.deepEqual(paginateItems([], 3, 50), {
    pageItems: [],
    page: 1,
    pageCount: 1,
    startIndex: 0,
    endIndex: 0,
    total: 0,
  });
});

test('paginateItems returns the whole list when it fits on one page', () => {
  const items = ['a', 'b', 'c', 'd', 'e'];
  assert.deepEqual(paginateItems(items, 1, 10), {
    pageItems: items,
    page: 1,
    pageCount: 1,
    startIndex: 1,
    endIndex: 5,
    total: 5,
  });
});

test('paginateItems slices multi-page lists and tracks indexes', () => {
  const items = Array.from({ length: 120 }, (_, index) => index + 1);

  const firstPage = paginateItems(items, 1, 50);
  assert.equal(firstPage.page, 1);
  assert.equal(firstPage.pageCount, 3);
  assert.equal(firstPage.total, 120);
  assert.equal(firstPage.startIndex, 1);
  assert.equal(firstPage.endIndex, 50);
  assert.deepEqual(firstPage.pageItems, items.slice(0, 50));

  const secondPage = paginateItems(items, 2, 50);
  assert.equal(secondPage.page, 2);
  assert.equal(secondPage.pageCount, 3);
  assert.equal(secondPage.startIndex, 51);
  assert.equal(secondPage.endIndex, 100);
  assert.deepEqual(secondPage.pageItems, items.slice(50, 100));

  const lastPage = paginateItems(items, 3, 50);
  assert.equal(lastPage.page, 3);
  assert.equal(lastPage.pageCount, 3);
  assert.equal(lastPage.startIndex, 101);
  assert.equal(lastPage.endIndex, 120);
  assert.deepEqual(lastPage.pageItems, items.slice(100, 120));
});

test('paginateItems reports partial last pages accurately', () => {
  const items = Array.from({ length: 45 }, (_, index) => `row-${index + 1}`);
  const lastPage = paginateItems(items, 3, 20);
  assert.equal(lastPage.pageCount, 3);
  assert.equal(lastPage.pageItems.length, 5);
  assert.equal(lastPage.startIndex, 41);
  assert.equal(lastPage.endIndex, 45);
  assert.deepEqual(lastPage.pageItems, items.slice(40));
});

test('paginateItems clamps out-of-range page numbers', () => {
  const items = Array.from({ length: 25 }, (_, index) => index + 1);

  const belowRange = paginateItems(items, 0, 10);
  assert.equal(belowRange.page, 1);
  assert.equal(belowRange.startIndex, 1);
  assert.equal(belowRange.endIndex, 10);
  assert.deepEqual(belowRange.pageItems, items.slice(0, 10));

  const negativePage = paginateItems(items, -5, 10);
  assert.equal(negativePage.page, 1);
  assert.equal(negativePage.startIndex, 1);
  assert.equal(negativePage.endIndex, 10);

  const aboveRange = paginateItems(items, 99, 10);
  assert.equal(aboveRange.page, 3);
  assert.equal(aboveRange.pageCount, 3);
  assert.equal(aboveRange.startIndex, 21);
  assert.equal(aboveRange.endIndex, 25);
  assert.deepEqual(aboveRange.pageItems, items.slice(20));

  const nonFinitePage = paginateItems(items, Number.NaN, 10);
  assert.equal(nonFinitePage.page, 1);
  assert.equal(nonFinitePage.startIndex, 1);
});
