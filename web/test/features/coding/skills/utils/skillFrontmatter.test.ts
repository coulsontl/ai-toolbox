import assert from 'node:assert/strict';
import test from 'node:test';

import { parseFrontmatterLine, splitSkillFrontmatter } from '../../../../../features/coding/skills/utils/skillFrontmatter.ts';

test('splitSkillFrontmatter keeps frontmatter line structure and returns the body', () => {
  const content = [
    '---',
    'name: archify',
    'description: make diagrams',
    'metadata:',
    '  version: "2.17"',
    '---',
    '',
    '# Archify',
    '',
    'Body text.',
  ].join('\n');

  const parts = splitSkillFrontmatter(content);
  assert.equal(parts.frontmatter, 'name: archify\ndescription: make diagrams\nmetadata:\n  version: "2.17"');
  assert.equal(parts.body, '# Archify\n\nBody text.');
});

test('splitSkillFrontmatter handles CRLF and the ... terminator', () => {
  const parts = splitSkillFrontmatter('---\r\nname: x\r\n...\r\nbody');
  assert.equal(parts.frontmatter, 'name: x');
  assert.equal(parts.body, 'body');
});

test('splitSkillFrontmatter leaves documents without frontmatter untouched', () => {
  assert.deepEqual(splitSkillFrontmatter('# Title\n\ntext'), { frontmatter: null, body: '# Title\n\ntext' });
  assert.deepEqual(splitSkillFrontmatter(''), { frontmatter: null, body: '' });
});

test('splitSkillFrontmatter treats an unterminated block as body', () => {
  const content = '---\nname: x\ndescription: cut off';
  assert.deepEqual(splitSkillFrontmatter(content), { frontmatter: null, body: content });
});

test('splitSkillFrontmatter returns null frontmatter for an empty block', () => {
  assert.deepEqual(splitSkillFrontmatter('---\n---\nbody'), { frontmatter: null, body: 'body' });
});

test('parseFrontmatterLine splits key and value at the first colon only', () => {
  assert.deepEqual(parseFrontmatterLine('name: archify'), { indent: '', key: 'name:', value: ' archify' });
  assert.deepEqual(parseFrontmatterLine('  version: "2.17"'), { indent: '  ', key: 'version:', value: ' "2.17"' });
  assert.deepEqual(parseFrontmatterLine('description: Use when: x'), {
    indent: '',
    key: 'description:',
    value: ' Use when: x',
  });
  assert.equal(parseFrontmatterLine('  - item'), null);
  assert.equal(parseFrontmatterLine(''), null);
});