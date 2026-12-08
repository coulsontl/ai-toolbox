/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type { TFunction } from 'i18next';

import {
  DEFAULT_PREVIEW_SAMPLES,
  countPersonaOverrides,
  countPersonaPromptSyncTargets,
  filterPersonas,
  findPersonaOverrideReferrers,
  findStalePersonaTargetKeys,
  formatGlobListInput,
  formatPersonaScopeSummary,
  isValidPersonaId,
  parseGlobListInput,
  parsePersonaFrontmatter,
  personaAppendPositionLabel,
  personaApplyTargetLabel,
  personaModeDescription,
  personaModeLabel,
  personaPreviewSampleText,
  personaPromptLayerLabel,
  personaScopeModeLabel,
  sanitizePersonaId,
  stripPersonaFrontmatter,
  summarizePersonaBatchDelete,
  type PersonaPreviewProtocol,
} from '../../../../../features/coding/plugins/utils/personaHelpers.ts';

interface TranslateOptions {
  [key: string]: unknown;
}

const fakeT = ((key: string, options?: TranslateOptions) => (
  options ? `${key}:${JSON.stringify(options)}` : key
)) as unknown as TFunction;

const samplePersonas = [
  { id: 'neutral', name: '中性模板', description: '起步模板', body: 'abc' },
  { id: 'terse', name: '极简', description: '只回答，不解释', body: 'abcd' },
  { id: 'reviewer', name: '审阅者', description: '严格检查错误处理', body: 'abcde' },
];

test('stripPersonaFrontmatter removes a leading YAML block', () => {
  const raw = [
    '---',
    'id: reviewer',
    'name: 审阅者',
    'description: 严格检查',
    '---',
    '',
    '# 正文',
    '',
    '只给结论。',
  ].join('\n');
  assert.equal(stripPersonaFrontmatter(raw), '# 正文\n\n只给结论。');
  assert.equal(
    stripPersonaFrontmatter('---\nid: x\n---\n正文'),
    '正文',
  );
});

test('stripPersonaFrontmatter handles CRLF and documents without frontmatter', () => {
  const crlf = '---\r\nid: crlf\r\n---\r\n\r\n正文内容\r\n';
  assert.equal(stripPersonaFrontmatter(crlf), '正文内容');
  assert.equal(stripPersonaFrontmatter('  纯正文  '), '纯正文');
  // A block that never closes is not frontmatter.
  assert.equal(stripPersonaFrontmatter('---\nid: open\n正文'), '---\nid: open\n正文');
});

test('stripPersonaFrontmatter only closes on a complete --- line', () => {
  // `---not-a-close` and `----` inside the block are body text, not delimiters.
  const unclosed = '---\nid: x\n---not-a-close\nbody';
  assert.equal(stripPersonaFrontmatter(unclosed), unclosed);
  assert.deepEqual(parsePersonaFrontmatter(unclosed).hasFrontmatter, false);

  const rule = '---\nid: x\n----\nbody';
  assert.equal(stripPersonaFrontmatter(rule), rule);

  // A real closing line still ends the block, including on the last line.
  assert.equal(stripPersonaFrontmatter('---\nid: x\n---'), '');
  assert.equal(
    stripPersonaFrontmatter('---\nid: x\n---\nfirst\n---not-a-close\nsecond'),
    'first\n---not-a-close\nsecond',
  );

  // CRLF documents normalize before matching.
  assert.equal(
    stripPersonaFrontmatter('---\r\nid: crlf\r\n---foo\r\nbody'),
    '---\r\nid: crlf\r\n---foo\r\nbody'.replace(/\r\n/g, '\n'),
  );
});

test('plain --- rules are ordinary markdown, not frontmatter', () => {
  const raw = '---\n第一节\n---\n第二节';
  assert.equal(stripPersonaFrontmatter(raw), raw);
  const parsed = parsePersonaFrontmatter(raw);
  assert.equal(parsed.hasFrontmatter, false);
  assert.equal(parsed.body, raw);
  assert.equal(parsed.name, '');

  // A delimiter block with only a list still counts as metadata.
  const listed = parsePersonaFrontmatter('---\nharness:\n  - codex\n---\n正文');
  assert.equal(listed.hasFrontmatter, true);
  assert.deepEqual(listed.harness, ['codex']);
});

test('parsePersonaFrontmatter extracts id, name, description and order', () => {
  const parsed = parsePersonaFrontmatter([
    '---',
    'id: "reviewer"',
    'name: 严格审阅者',
    'description: 先看错误处理',
    'order: 3',
    '---',
    '正文',
  ].join('\n'));
  assert.equal(parsed.hasFrontmatter, true);
  assert.equal(parsed.id, 'reviewer');
  assert.equal(parsed.name, '严格审阅者');
  assert.equal(parsed.description, '先看错误处理');
  assert.equal(parsed.order, 3);
  assert.deepEqual(parsed.harness, []);
  assert.deepEqual(parsed.model, []);
  assert.equal(parsed.body, '正文');
});

test('parsePersonaFrontmatter reads inline and block harness/model globs', () => {
  const inline = parsePersonaFrontmatter([
    '---',
    'id: inline',
    'harness: [claude, codex]',
    'model: claude-sonnet-*, gpt-5*',
    '---',
    '正文',
  ].join('\n'));
  assert.deepEqual(inline.harness, ['claude', 'codex']);
  assert.deepEqual(inline.model, ['claude-sonnet-*', 'gpt-5*']);

  const block = parsePersonaFrontmatter([
    '---',
    'id: block',
    'order: "7"',
    'harness:',
    '  - claude',
    '  - codex',
    'model:',
    '  - "*"',
    '---',
    '正文',
  ].join('\n'));
  assert.equal(block.order, 7);
  assert.deepEqual(block.harness, ['claude', 'codex']);
  assert.deepEqual(block.model, ['*']);

  const invalidOrder = parsePersonaFrontmatter([
    '---',
    'id: bad-order',
    'order: first',
    '---',
    '正文',
  ].join('\n'));
  assert.equal(invalidOrder.order, null);
});

test('parseGlobListInput and formatGlobListInput round-trip clean lists', () => {
  assert.deepEqual(parseGlobListInput('claude, codex'), ['claude', 'codex']);
  assert.deepEqual(parseGlobListInput(' claude，codex\nclaude '), ['claude', 'codex']);
  assert.deepEqual(parseGlobListInput(' , , '), []);
  assert.equal(formatGlobListInput(['claude', 'codex']), 'claude, codex');
  assert.equal(formatGlobListInput(['*']), '*');
  assert.equal(formatGlobListInput(undefined), '');
  assert.deepEqual(
    parseGlobListInput(formatGlobListInput(['claude-sonnet-*', 'gpt-5*'])),
    ['claude-sonnet-*', 'gpt-5*'],
  );
});

test('parsePersonaFrontmatter falls back to title/desc and reports missing blocks', () => {
  const parsed = parsePersonaFrontmatter([
    '---',
    'title: 极简模式',
    'desc: 只给答案',
    '---',
    '正文',
  ].join('\n'));
  assert.equal(parsed.name, '极简模式');
  assert.equal(parsed.description, '只给答案');
  assert.equal(parsed.id, '');

  const plain = parsePersonaFrontmatter('  just text  ');
  assert.equal(plain.hasFrontmatter, false);
  assert.equal(plain.body, 'just text');
  assert.equal(plain.name, '');
});

test('filterPersonas matches name, id and description case-insensitively', () => {
  assert.deepEqual(
    filterPersonas(samplePersonas, 'REVIEW').map((item) => item.id),
    ['reviewer'],
  );
  assert.deepEqual(
    filterPersonas(samplePersonas, '只回答').map((item) => item.id),
    ['terse'],
  );
  assert.deepEqual(
    filterPersonas(samplePersonas, '中性').map((item) => item.id),
    ['neutral'],
  );
  assert.equal(filterPersonas(samplePersonas, '   ').length, 3);
  assert.equal(filterPersonas(samplePersonas, 'missing').length, 0);
});

test('countPersonaOverrides counts tools with a persona or mode', () => {
  assert.equal(countPersonaOverrides({ overrides: {} }), 0);
  assert.equal(countPersonaOverrides({
    overrides: {
      claude: { personaId: 'terse' },
      codex: { mode: 'append' },
      gemini: { personaId: '', mode: null },
      opencode: {},
    },
  }), 2);
});

test('findPersonaOverrideReferrers lists overrides pointing at a persona', () => {
  const settings = {
    overrides: {
      claude: { personaId: 'terse' },
      codex: { personaId: ' terse ' },
      gemini: { personaId: 'reviewer' },
      opencode: {},
    },
  };
  assert.deepEqual(findPersonaOverrideReferrers(settings, 'terse'), ['claude', 'codex']);
  assert.deepEqual(findPersonaOverrideReferrers(settings, 'missing'), []);
  assert.deepEqual(findPersonaOverrideReferrers({ overrides: {} }, 'terse'), []);
});

test('findStalePersonaTargetKeys reports unknown scope and override keys', () => {
  const settings = {
    scopeTargets: ['claude', 'ghost', 'claude'],
    overrides: {
      ghost: { personaId: 'terse' },
      codex: { mode: 'append' as const },
      vanished: {},
    },
  };
  assert.deepEqual(
    findStalePersonaTargetKeys(settings, ['claude', 'codex']),
    ['ghost', 'vanished'],
  );
  assert.deepEqual(
    findStalePersonaTargetKeys({ scopeTargets: [], overrides: {} }, ['claude']),
    [],
  );
});

test('personaPromptLayerLabel maps known layers and passes others through', () => {
  assert.equal(
    personaPromptLayerLabel('system', fakeT),
    'plugins.personas.promptLayer.system',
  );
  assert.equal(
    personaPromptLayerLabel('rules', fakeT),
    'plugins.personas.promptLayer.rules',
  );
  assert.equal(
    personaPromptLayerLabel('user_context', fakeT),
    'plugins.personas.promptLayer.userContext',
  );
  assert.equal(personaPromptLayerLabel('custom_layer', fakeT), 'custom_layer');
  assert.equal(personaPromptLayerLabel(undefined, fakeT), '');
});

test('formatPersonaScopeSummary reports scope mode and override count', () => {
  const base = { scopeTargets: ['claude', 'codex'] };
  assert.match(
    formatPersonaScopeSummary(
      { ...base, scopeMode: 'all', overrides: {} },
      fakeT,
    ),
    /summaryAll$/,
  );
  assert.match(
    formatPersonaScopeSummary(
      { ...base, scopeMode: 'all', overrides: { claude: { personaId: 'terse' } } },
      fakeT,
    ),
    /summaryAllOverrides:.*"count":1/,
  );
  assert.match(
    formatPersonaScopeSummary(
      { ...base, scopeMode: 'include', overrides: {} },
      fakeT,
    ),
    /summaryInclude:.*"count":2.*"overrides":0/,
  );
  assert.match(
    formatPersonaScopeSummary(
      { ...base, scopeMode: 'exclude', overrides: {} },
      fakeT,
    ),
    /summaryExclude:.*"count":2.*"overrides":0/,
  );
});

test('formatPersonaScopeSummary appends prompt sync targets for gateway_and_prompts', () => {
  const base = {
    scopeMode: 'all' as const,
    scopeTargets: [],
    overrides: {},
    syncPromptClis: ['claudecode', 'codex'],
  };
  assert.equal(
    formatPersonaScopeSummary({ ...base, applyTarget: 'gateway_only' }, fakeT),
    'plugins.personas.scope.summaryAll',
  );
  assert.match(
    formatPersonaScopeSummary({ ...base, applyTarget: 'gateway_and_prompts' }, fakeT),
    /summaryAll · plugins\.personas\.scope\.summaryPromptSync:.*"count":2/,
  );
  // Absent fields (older stored settings) keep the pre-existing summary.
  assert.equal(
    formatPersonaScopeSummary({ scopeMode: 'all', scopeTargets: [], overrides: {} }, fakeT),
    'plugins.personas.scope.summaryAll',
  );
});

test('prompt sync helpers count CLIs and label apply targets', () => {
  assert.equal(countPersonaPromptSyncTargets({ syncPromptClis: ['a', 'b'] }), 2);
  assert.equal(countPersonaPromptSyncTargets({ syncPromptClis: [] }), 0);
  assert.equal(
    personaApplyTargetLabel('gateway_only', fakeT),
    'plugins.personas.applyTarget.gatewayOnly',
  );
  assert.equal(
    personaApplyTargetLabel('gateway_and_prompts', fakeT),
    'plugins.personas.applyTarget.gatewayAndPrompts',
  );
});

test('isValidPersonaId mirrors the Rust validator', () => {
  assert.equal(isValidPersonaId('neutral'), true);
  assert.equal(isValidPersonaId('my.persona_2-x'), true);
  assert.equal(isValidPersonaId('a'), true);
  assert.equal(isValidPersonaId(`a${'b'.repeat(63)}`), true);
  assert.equal(isValidPersonaId(`a${'b'.repeat(64)}`), false);
  assert.equal(isValidPersonaId(''), false);
  assert.equal(isValidPersonaId('-leading'), false);
  assert.equal(isValidPersonaId('with space'), false);
  assert.equal(isValidPersonaId('..'), false);
  assert.equal(isValidPersonaId('a..b'), false);
  assert.equal(isValidPersonaId('active'), false);
  assert.equal(isValidPersonaId('.active'), false);
});

test('sanitizePersonaId normalizes file stems and names', () => {
  assert.equal(sanitizePersonaId('Strict Reviewer'), 'strict-reviewer');
  assert.equal(sanitizePersonaId('  my.persona_2  '), 'my.persona_2');
  assert.equal(sanitizePersonaId('中文人设'), '');
  assert.equal(sanitizePersonaId('.hidden'), 'p-.hidden');
  assert.equal(sanitizePersonaId('---'), '');
  assert.equal(sanitizePersonaId('active'), '');
});

test('mode/scope labels use the literal translation keys', () => {
  assert.equal(personaModeLabel('replace', fakeT), 'plugins.personas.mode.replace');
  assert.equal(personaModeLabel('strict', fakeT), 'plugins.personas.mode.strict');
  assert.equal(personaModeLabel('append', fakeT), 'plugins.personas.mode.append');
  assert.equal(personaModeLabel('off', fakeT), 'plugins.personas.mode.off');
  assert.equal(
    personaModeDescription('append', fakeT),
    'plugins.personas.mode.appendHint',
  );
  assert.equal(
    personaScopeModeLabel('include', fakeT),
    'plugins.personas.scope.modeInclude',
  );
  assert.equal(
    personaAppendPositionLabel('prepend', fakeT),
    'plugins.personas.scope.prepend',
  );
});

test('built-in preview samples cover the four wire protocols', () => {
  const protocols: PersonaPreviewProtocol[] = [
    'anthropic',
    'openai_chat',
    'openai_responses',
    'gemini',
  ];
  for (const protocol of protocols) {
    assert.equal(typeof DEFAULT_PREVIEW_SAMPLES[protocol], 'object');
    const text = personaPreviewSampleText(protocol);
    assert.equal(typeof text, 'string');
    assert.doesNotThrow(() => JSON.parse(text));
  }

  const anthropicSystem = DEFAULT_PREVIEW_SAMPLES.anthropic.system;
  assert.ok(Array.isArray(anthropicSystem));
  assert.deepEqual(
    (anthropicSystem[0] as Record<string, unknown>).cache_control,
    { type: 'ephemeral' },
  );

  const chatMessages = DEFAULT_PREVIEW_SAMPLES.openai_chat.messages;
  assert.ok(Array.isArray(chatMessages));
  assert.equal((chatMessages[0] as Record<string, unknown>).role, 'developer');
  assert.equal((chatMessages[1] as Record<string, unknown>).role, 'user');

  assert.equal(
    typeof DEFAULT_PREVIEW_SAMPLES.openai_responses.instructions,
    'string',
  );
  const geminiSystem = DEFAULT_PREVIEW_SAMPLES.gemini.systemInstruction;
  assert.ok(Array.isArray((geminiSystem as Record<string, unknown>).parts));
});

test('summarizePersonaBatchDelete scopes targets to visible rows and enforces keep-one guard', () => {
  const settings = {
    activePersonaId: 'terse',
    overrides: {
      claude: { personaId: 'terse' },
      codex: { personaId: ' reviewer ' },
      gemini: { personaId: 'neutral' },
    },
  };

  // Selecting two of three personas is allowed and merges referrers + active flag.
  const partial = summarizePersonaBatchDelete(
    samplePersonas,
    samplePersonas,
    new Set(['terse', 'reviewer']),
    settings,
  );
  assert.deepEqual(partial.targetIds, ['terse', 'reviewer']);
  assert.equal(partial.remainingCount, 1);
  assert.equal(partial.canDelete, true);
  assert.equal(partial.violatesLastGuard, false);
  assert.equal(partial.includesActive, true);
  assert.deepEqual(partial.overrideReferrers, ['claude', 'codex']);

  // Selecting all personas triggers the keep-one guard.
  const all = summarizePersonaBatchDelete(
    samplePersonas,
    samplePersonas,
    new Set(['neutral', 'terse', 'reviewer']),
    settings,
  );
  assert.equal(all.remainingCount, 0);
  assert.equal(all.canDelete, false);
  assert.equal(all.violatesLastGuard, true);

  // Under a search filter, hidden selected ids are excluded from deletion,
  // and deleting all visible matches is allowed when hidden personas remain.
  const filtered = summarizePersonaBatchDelete(
    samplePersonas,
    [samplePersonas[2]],
    new Set(['terse', 'reviewer']),
    settings,
  );
  assert.deepEqual(filtered.targetIds, ['reviewer']);
  assert.equal(filtered.remainingCount, 2);
  assert.equal(filtered.canDelete, true);
  assert.equal(filtered.includesActive, false);
  assert.deepEqual(filtered.overrideReferrers, ['codex']);

  // Empty selection cannot delete and does not trigger the last-persona guard.
  const empty = summarizePersonaBatchDelete(samplePersonas, samplePersonas, new Set(), settings);
  assert.equal(empty.canDelete, false);
  assert.equal(empty.violatesLastGuard, false);
  assert.deepEqual(empty.overrideReferrers, []);
});
