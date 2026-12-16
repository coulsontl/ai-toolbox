import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const readSource = (relativePath: string) =>
  readFileSync(new URL(relativePath, import.meta.url), 'utf8');

const chartSource = readSource(
  '../../../../../features/coding/gateway/components/GatewayCustomChartCard.tsx',
);

const sliceBetween = (source: string, startMarker: string, endMarker: string) => {
  const start = source.indexOf(startMarker);
  const end = source.indexOf(endMarker, start + startMarker.length);
  assert.ok(
    start >= 0 && end > start,
    `expected both "${startMarker}" and "${endMarker}" to exist in order`,
  );
  return source.slice(start, end);
};

test('rank chart leaves enough room for truncated category labels', () => {
  const axisMatch = /<YAxis\s+type="category"[\s\S]*?width=\{(\d+)\}[\s\S]*?tickFormatter=\{\(value\) => truncateAxisLabel\(String\(value\), (\d+)\)\}/.exec(
    chartSource,
  );
  assert.ok(axisMatch, 'expected the rank chart YAxis to truncate labels with an explicit maxUnits');
  const axisWidth = Number(axisMatch[1]);
  const maxUnits = Number(axisMatch[2]);
  assert.ok(axisWidth >= 132, `expected YAxis width >= 132, got ${axisWidth}`);
  assert.ok(maxUnits <= 16, `expected maxUnits <= 16, got ${maxUnits}`);
  assert.match(chartSource, /<YAxis\s+type="category"[\s\S]*?tickMargin=\{8\}/);
});

test('rank chart tooltip keeps the full model name', () => {
  const rankBranch = sliceBetween(
    chartSource,
    "} else if (widget.kind === 'dimension_rank_bar') {",
    'const showTrendSwitch',
  );
  assert.match(rankBranch, /<ChartTooltipCard\s+title=\{row\.label\}/);
});
