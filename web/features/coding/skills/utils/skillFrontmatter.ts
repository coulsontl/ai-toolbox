export interface SkillDocumentParts {
  frontmatter: string | null;
  body: string;
}

/**
 * Split a SKILL.md leading YAML frontmatter from its Markdown body.
 *
 * The markdown renderer folds consecutive frontmatter lines into one paragraph,
 * so the caller renders `frontmatter` verbatim and only feeds `body` to
 * MarkdownPreview. Unterminated frontmatter (e.g. a truncated document) is
 * returned untouched as body.
 */
export const splitSkillFrontmatter = (content: string): SkillDocumentParts => {
  const lines = content.split(/\r?\n/);
  if (lines[0]?.trim() !== '---') return { frontmatter: null, body: content };

  const end = lines.findIndex((line, index) => index > 0 && (line.trim() === '---' || line.trim() === '...'));
  if (end === -1) return { frontmatter: null, body: content };

  const block = lines.slice(1, end);
  while (block.length > 0 && block[0].trim() === '') block.shift();
  while (block.length > 0 && block[block.length - 1].trim() === '') block.pop();

  return {
    frontmatter: block.length > 0 ? block.join('\n') : null,
    body: lines.slice(end + 1).join('\n').replace(/^\n+/, ''),
  };
};

export interface FrontmatterLine {
  indent: string;
  key: string;
  value: string;
}

/** Split one frontmatter line into `key:` and value so the UI can style them
 * differently; non `key: value` lines (list items, bare text) return null. */
export const parseFrontmatterLine = (line: string): FrontmatterLine | null => {
  const match = /^(\s*)([^#\s][^:]*):(\s*)(.*)$/.exec(line);
  if (!match) return null;
  const [, indent, key, gap, value] = match;
  return { indent, key: `${key}:`, value: `${gap}${value}` };
};