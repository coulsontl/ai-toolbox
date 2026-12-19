import assert from 'node:assert/strict';
import test from 'node:test';

import {
  parseFrontmatterLine,
  parseFrontmatterLines,
  splitSkillFrontmatter,
} from '../../../../../features/coding/skills/utils/skillFrontmatter.ts';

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

test('splitSkillFrontmatter ignores indented delimiters inside block scalars', () => {
  const content = [
    '---',
    'name: x',
    'description: |',
    '  first line',
    '  ---',
    '  ...',
    '  last line',
    '---',
    'body',
  ].join('\n');
  const parts = splitSkillFrontmatter(content);
  assert.equal(
    parts.frontmatter,
    'name: x\ndescription: |\n  first line\n  ---\n  ...\n  last line',
  );
  assert.equal(parts.body, 'body');
});

test('splitSkillFrontmatter rejects an indented opening delimiter', () => {
  const content = '  ---\nname: x\n---\nbody';
  assert.deepEqual(splitSkillFrontmatter(content), { frontmatter: null, body: content });
});

test('splitSkillFrontmatter leaves horizontal-rule Markdown untouched', () => {
  const withHeading = '---\n# Title\n\nText\n---\nMore';
  assert.deepEqual(splitSkillFrontmatter(withHeading), { frontmatter: null, body: withHeading });

  const plain = '---\nTitle\n---\nBody';
  assert.deepEqual(splitSkillFrontmatter(plain), { frontmatter: null, body: plain });
});

test('splitSkillFrontmatter accepts a UTF-8 BOM and trailing delimiter whitespace', () => {
  const bomParts = splitSkillFrontmatter('\uFEFF---\nname: x\n---\nbody');
  assert.equal(bomParts.frontmatter, 'name: x');
  assert.equal(bomParts.body, 'body');

  const spacedParts = splitSkillFrontmatter('---  \nname: x\n...  \nbody');
  assert.equal(spacedParts.frontmatter, 'name: x');
  assert.equal(spacedParts.body, 'body');
});

test('splitSkillFrontmatter returns an empty body for frontmatter-only documents', () => {
  assert.deepEqual(splitSkillFrontmatter('---\nname: x\n---\n'), { frontmatter: 'name: x', body: '' });
});

test('parseFrontmatterLine only accepts YAML mapping keys followed by whitespace or line end', () => {
  assert.equal(parseFrontmatterLine('  Use when: the user asks'), null);
  assert.equal(parseFrontmatterLine('  - list: item'), null);
  assert.equal(parseFrontmatterLine('https://example.com'), null);
  assert.deepEqual(parseFrontmatterLine('metadata:'), { indent: '', key: 'metadata:', value: '' });
});

test('parseFrontmatterLines treats block scalar continuation lines as plain text', () => {
  const lines = [
    'description: |',
    '  Use when: the user asks',
    '  ---',
    '',
    'name: x',
    'metadata:',
    '  description: >-',
    '    note: keep colon',
    '  version: "2.17"',
    '  tags:',
    '    - a: b',
  ];
  assert.deepEqual(parseFrontmatterLines(lines.join('\n')), [
    { line: 'description: |', parts: { indent: '', key: 'description:', value: ' |' } },
    { line: '  Use when: the user asks', parts: null },
    { line: '  ---', parts: null },
    { line: '', parts: null },
    { line: 'name: x', parts: { indent: '', key: 'name:', value: ' x' } },
    { line: 'metadata:', parts: { indent: '', key: 'metadata:', value: '' } },
    { line: '  description: >-', parts: { indent: '  ', key: 'description:', value: ' >-' } },
    { line: '    note: keep colon', parts: null },
    { line: '  version: "2.17"', parts: { indent: '  ', key: 'version:', value: ' "2.17"' } },
    { line: '  tags:', parts: { indent: '  ', key: 'tags:', value: '' } },
    { line: '    - a: b', parts: null },
  ]);
});
