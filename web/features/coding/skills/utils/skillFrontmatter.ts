export interface SkillDocumentParts {
  frontmatter: string | null;
  body: string;
}

const stripTrailingWhitespace = (line: string): string => line.replace(/\s+$/, '');

/** Only a column-0 `---` (optional BOM, optional trailing whitespace) opens frontmatter. */
const isOpeningDelimiter = (line: string | undefined): boolean =>
  stripTrailingWhitespace((line ?? '').replace(/^\uFEFF/, '')) === '---';

/** Closing delimiters must also start at column 0 so indented `---` inside a
 * YAML block scalar is not mistaken for the end of frontmatter. */
const isClosingDelimiter = (line: string): boolean => {
  const trimmed = stripTrailingWhitespace(line);
  return trimmed === '---' || trimmed === '...';
};

/**
 * Split a SKILL.md leading YAML frontmatter from its Markdown body.
 *
 * The markdown renderer folds consecutive frontmatter lines into one paragraph,
 * so the caller renders `frontmatter` verbatim and only feeds `body` to
 * MarkdownPreview. Unterminated frontmatter (e.g. a truncated document) is
 * returned untouched as body. A non-empty block without any `key:` line (e.g.
 * Markdown starting with a `---` horizontal rule) is also left untouched.
 */
export const splitSkillFrontmatter = (content: string): SkillDocumentParts => {
  const lines = content.split(/\r?\n/);
  if (!isOpeningDelimiter(lines[0])) return { frontmatter: null, body: content };

  const end = lines.findIndex((line, index) => index > 0 && isClosingDelimiter(line));
  if (end === -1) return { frontmatter: null, body: content };

  const block = lines.slice(1, end);
  while (block.length > 0 && block[0].trim() === '') block.shift();
  while (block.length > 0 && block[block.length - 1].trim() === '') block.pop();

  if (block.length > 0 && !block.some((line) => parseFrontmatterLine(line) !== null)) {
    return { frontmatter: null, body: content };
  }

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
 * differently. Only YAML mapping entries whose colon is followed by
 * whitespace or end-of-line match; list items, bare text, URLs and inline
 * prose like `Use when: ...` return null. */
export const parseFrontmatterLine = (line: string): FrontmatterLine | null => {
  const match = /^([ \t]*)([^\s:#]+):([ \t]+|$)(.*)$/.exec(line);
  if (!match) return null;
  const [, indent, key, gap, value] = match;
  return { indent, key: `${key}:`, value: `${gap}${value}` };
};

export interface ParsedFrontmatterLine {
  line: string;
  parts: FrontmatterLine | null;
}

const BLOCK_SCALAR_INDICATOR = /^[|>][+-]?\d*$/;

const leadingIndentWidth = (line: string): number => {
  let width = 0;
  while (width < line.length && (line[width] === ' ' || line[width] === '\t')) width += 1;
  return width;
};

/**
 * Parse every frontmatter line for rendering. Lines inside a YAML block scalar
 * (`|` / `>`) continuation are returned with `parts: null` so they render as
 * plain text instead of being mistaken for `key:` mappings.
 */
export const parseFrontmatterLines = (frontmatter: string): ParsedFrontmatterLine[] => {
  let blockScalarIndent: number | null = null;
  return frontmatter.split('\n').map((line) => {
    if (blockScalarIndent !== null) {
      const isContinuation = line.trim() === '' || leadingIndentWidth(line) > blockScalarIndent;
      if (isContinuation) return { line, parts: null };
      blockScalarIndent = null;
    }
    const parts = parseFrontmatterLine(line);
    if (parts && BLOCK_SCALAR_INDICATOR.test(parts.value.trim())) {
      blockScalarIndent = parts.indent.length;
    }
    return { line, parts };
  });
};
