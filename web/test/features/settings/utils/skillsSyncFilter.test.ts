import assert from 'node:assert/strict';
import test from 'node:test';

import {
  SKILLS_GROUP_FILTER_ALL,
  SKILLS_GROUP_FILTER_UNGROUPED,
  applyBatchSkillIdsSelection,
  computeEffectiveSkillSyncCount,
  filterManagedSkillsForPicker,
  normalizeSkillsSyncMode,
  pruneExistingSkillIds,
  resolveSkillGroupName,
  toggleSkillIdsSelection,
} from '../../../../features/settings/utils/skillsSyncFilter.ts';

const groupsById = new Map<string, string>([
  ['group-research', 'Research'],
  ['group-writing', 'Writing'],
]);

const skills = [
  {
    id: 'skill-alpha',
    name: 'Alpha Reviewer',
    description: 'Reviews pull requests carefully',
    tags: ['review', 'git'],
    group_id: 'group-research',
    management_enabled: true,
  },
  {
    id: 'builtin:ai-toolbox',
    name: 'AI Toolbox Guide',
    description: null,
    tags: [],
    group_id: 'group-writing',
    management_enabled: false,
  },
  {
    id: 'skill-ungrouped',
    name: 'Loose Notes',
    description: 'Scratchpad helper',
    tags: ['notes'],
    group_id: null,
    management_enabled: true,
  },
];

test('normalizeSkillsSyncMode accepts known modes and falls back to all', () => {
  assert.equal(normalizeSkillsSyncMode('all'), 'all');
  assert.equal(normalizeSkillsSyncMode('include'), 'include');
  assert.equal(normalizeSkillsSyncMode('exclude'), 'exclude');
  assert.equal(normalizeSkillsSyncMode(undefined), 'all');
  assert.equal(normalizeSkillsSyncMode(''), 'all');
  assert.equal(normalizeSkillsSyncMode('INCLUDE'), 'all');
  assert.equal(normalizeSkillsSyncMode('unexpected'), 'all');
});

test('computeEffectiveSkillSyncCount handles all mode including empty lists', () => {
  assert.deepEqual(computeEffectiveSkillSyncCount(skills, 'all', []), {
    syncedCount: 3,
    selectedExistingCount: 0,
    totalCount: 3,
  });
  assert.deepEqual(computeEffectiveSkillSyncCount(skills, 'all', ['skill-alpha']), {
    syncedCount: 3,
    selectedExistingCount: 1,
    totalCount: 3,
  });
  assert.deepEqual(computeEffectiveSkillSyncCount([], 'all', []), {
    syncedCount: 0,
    selectedExistingCount: 0,
    totalCount: 0,
  });
});

test('computeEffectiveSkillSyncCount include mode counts only existing unique ids', () => {
  assert.deepEqual(
    computeEffectiveSkillSyncCount(skills, 'include', [
      'skill-alpha',
      'skill-alpha',
      'deleted-skill',
      'builtin:ai-toolbox',
    ]),
    {
      syncedCount: 2,
      selectedExistingCount: 2,
      totalCount: 3,
    },
  );
  assert.deepEqual(computeEffectiveSkillSyncCount(skills, 'include', []), {
    syncedCount: 0,
    selectedExistingCount: 0,
    totalCount: 3,
  });
  assert.deepEqual(
    computeEffectiveSkillSyncCount(skills, 'include', ['deleted-skill', 'another-stale']),
    {
      syncedCount: 0,
      selectedExistingCount: 0,
      totalCount: 3,
    },
  );
});

test('computeEffectiveSkillSyncCount exclude mode subtracts existing unique ids', () => {
  assert.deepEqual(
    computeEffectiveSkillSyncCount(skills, 'exclude', ['skill-alpha', 'deleted-skill']),
    {
      syncedCount: 2,
      selectedExistingCount: 1,
      totalCount: 3,
    },
  );
  assert.deepEqual(
    computeEffectiveSkillSyncCount(skills, 'exclude', [
      'skill-alpha',
      'builtin:ai-toolbox',
      'skill-ungrouped',
    ]),
    {
      syncedCount: 0,
      selectedExistingCount: 3,
      totalCount: 3,
    },
  );
  assert.deepEqual(computeEffectiveSkillSyncCount([], 'exclude', ['stale-id']), {
    syncedCount: 0,
    selectedExistingCount: 0,
    totalCount: 0,
  });
});

test('resolveSkillGroupName treats missing and stale group ids as ungrouped', () => {
  assert.equal(resolveSkillGroupName({ group_id: 'group-research' }, groupsById), 'Research');
  assert.equal(resolveSkillGroupName({ group_id: null }, groupsById), null);
  assert.equal(resolveSkillGroupName({ group_id: 'deleted-group' }, groupsById), null);
  assert.equal(resolveSkillGroupName({}, groupsById), null);
});

test('filterManagedSkillsForPicker returns everything for empty query and all filter', () => {
  assert.deepEqual(
    filterManagedSkillsForPicker(skills, groupsById, '', SKILLS_GROUP_FILTER_ALL),
    skills,
  );
  assert.deepEqual(
    filterManagedSkillsForPicker(skills, groupsById, '   ', SKILLS_GROUP_FILTER_ALL),
    skills,
  );
});

test('filterManagedSkillsForPicker matches name, description, tags, and group name case-insensitively', () => {
  const idsFor = (query: string) =>
    filterManagedSkillsForPicker(skills, groupsById, query, SKILLS_GROUP_FILTER_ALL).map(
      (skill) => skill.id,
    );

  assert.deepEqual(idsFor('ALPHA'), ['skill-alpha']);
  assert.deepEqual(idsFor('pull requests'), ['skill-alpha']);
  assert.deepEqual(idsFor('GIT'), ['skill-alpha']);
  assert.deepEqual(idsFor('writing'), ['builtin:ai-toolbox']);
  assert.deepEqual(idsFor('notes'), ['skill-ungrouped']);
  assert.deepEqual(idsFor('  research  '), ['skill-alpha']);
  assert.deepEqual(idsFor('no-such-skill'), []);
  assert.deepEqual(idsFor('TOOLBOX GUIDE'), ['builtin:ai-toolbox']);
});

test('filterManagedSkillsForPicker filters by group, ungrouped, and stale group ids', () => {
  assert.deepEqual(
    filterManagedSkillsForPicker(skills, groupsById, '', 'group-research').map((s) => s.id),
    ['skill-alpha'],
  );
  assert.deepEqual(
    filterManagedSkillsForPicker(skills, groupsById, '', SKILLS_GROUP_FILTER_UNGROUPED).map(
      (s) => s.id,
    ),
    ['skill-ungrouped'],
  );
  assert.deepEqual(
    filterManagedSkillsForPicker(skills, groupsById, '', 'deleted-group'),
    [],
  );

  const staleGroupSkills = [
    { id: 'stale-group-skill', name: 'Orphan', group_id: 'deleted-group' },
    ...skills,
  ];
  assert.deepEqual(
    filterManagedSkillsForPicker(
      staleGroupSkills,
      groupsById,
      '',
      SKILLS_GROUP_FILTER_UNGROUPED,
    ).map((s) => s.id),
    ['stale-group-skill', 'skill-ungrouped'],
  );
});

test('filterManagedSkillsForPicker combines group filter and search query', () => {
  assert.deepEqual(
    filterManagedSkillsForPicker(skills, groupsById, 'review', 'group-research').map(
      (s) => s.id,
    ),
    ['skill-alpha'],
  );
  assert.deepEqual(
    filterManagedSkillsForPicker(skills, groupsById, 'review', SKILLS_GROUP_FILTER_UNGROUPED),
    [],
  );
  assert.deepEqual(
    filterManagedSkillsForPicker(skills, groupsById, 'scratchpad', 'group-writing'),
    [],
  );
});

test('pruneExistingSkillIds drops stale ids and duplicates while preserving order', () => {
  assert.deepEqual(
    pruneExistingSkillIds(
      ['skill-ungrouped', 'stale', 'skill-alpha', 'skill-ungrouped', 'builtin:ai-toolbox'],
      new Set(['skill-alpha', 'skill-ungrouped', 'builtin:ai-toolbox']),
    ),
    ['skill-ungrouped', 'skill-alpha', 'builtin:ai-toolbox'],
  );
  assert.deepEqual(pruneExistingSkillIds([], new Set(['skill-alpha'])), []);
  assert.deepEqual(pruneExistingSkillIds(['stale'], new Set(['skill-alpha'])), []);
});

test('toggleSkillIdsSelection adds, removes, and prunes stale ids', () => {
  const existingIds = new Set(['skill-alpha', 'builtin:ai-toolbox', 'skill-ungrouped']);

  assert.deepEqual(toggleSkillIdsSelection([], 'skill-alpha', existingIds), ['skill-alpha']);
  assert.deepEqual(toggleSkillIdsSelection(['builtin:ai-toolbox'], 'skill-alpha', existingIds), [
    'builtin:ai-toolbox',
    'skill-alpha',
  ]);
  assert.deepEqual(toggleSkillIdsSelection(['skill-alpha'], 'skill-alpha', existingIds), []);
  assert.deepEqual(
    toggleSkillIdsSelection(
      ['deleted-skill', 'skill-alpha', 'skill-alpha'],
      'skill-ungrouped',
      existingIds,
    ),
    ['skill-alpha', 'skill-ungrouped'],
  );
  assert.deepEqual(toggleSkillIdsSelection(['deleted-skill', 'skill-alpha'], 'skill-alpha', existingIds), []);
  assert.deepEqual(
    toggleSkillIdsSelection(['deleted-skill', 'skill-alpha'], 'deleted-skill', existingIds),
    ['skill-alpha'],
  );
});

test('applyBatchSkillIdsSelection selects only existing visible ids without duplicates', () => {
  const existingIds = new Set(['skill-alpha', 'builtin:ai-toolbox', 'skill-ungrouped']);

  assert.deepEqual(
    applyBatchSkillIdsSelection(
      ['deleted-skill', 'skill-alpha'],
      ['skill-alpha', 'builtin:ai-toolbox', 'builtin:ai-toolbox', 'deleted-skill', 'skill-ungrouped'],
      true,
      existingIds,
    ),
    ['skill-alpha', 'builtin:ai-toolbox', 'skill-ungrouped'],
  );
  assert.deepEqual(
    applyBatchSkillIdsSelection([], ['skill-alpha', 'builtin:ai-toolbox'], true, existingIds),
    ['skill-alpha', 'builtin:ai-toolbox'],
  );
  assert.deepEqual(
    applyBatchSkillIdsSelection(['skill-ungrouped'], [], true, existingIds),
    ['skill-ungrouped'],
  );
});

test('applyBatchSkillIdsSelection deselects only visible ids and prunes stale ids', () => {
  const existingIds = new Set(['skill-alpha', 'builtin:ai-toolbox', 'skill-ungrouped']);

  assert.deepEqual(
    applyBatchSkillIdsSelection(
      ['skill-alpha', 'deleted-skill', 'builtin:ai-toolbox', 'skill-ungrouped'],
      ['builtin:ai-toolbox', 'skill-ungrouped'],
      false,
      existingIds,
    ),
    ['skill-alpha'],
  );
  assert.deepEqual(
    applyBatchSkillIdsSelection(
      ['deleted-skill', 'skill-alpha'],
      ['builtin:ai-toolbox'],
      false,
      existingIds,
    ),
    ['skill-alpha'],
  );
  assert.deepEqual(
    applyBatchSkillIdsSelection(
      ['skill-alpha', 'builtin:ai-toolbox', 'skill-ungrouped'],
      ['skill-alpha', 'builtin:ai-toolbox', 'skill-ungrouped'],
      false,
      existingIds,
    ),
    [],
  );
});
