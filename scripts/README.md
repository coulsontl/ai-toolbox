# Scripts

## run-web-tests.mjs

Run all frontend test files under `web/test/`.

Default usage:

```bash
pnpm test
```

Notes:

- Frontend tests should live under `web/test/` and mirror the source directory structure.
- The script discovers `.test.ts`, `.spec.ts`, and `.test.mjs` files recursively.
- For a single file, prefer Node's built-in runner directly:

```bash
node --test web/test/path/to/file.test.ts
```

## i18n-keys.mjs

Inspect and maintain translation keys without manually reading the full locale JSON files.

Common commands:

```bash
pnpm i18n:check
pnpm i18n:report
pnpm i18n:find-text "更多选项"
pnpm i18n:find-key claudecode.settings
pnpm i18n:prune --prefix codex.settings --write
```

Notes:

- `i18n:check` fails when statically used translation keys are missing from any locale, or locale key sets drift.
- `i18n:find-text` finds keys by translated copy.
- `i18n:find-key` shows values and static usage locations for a key or prefix.
- `i18n:prune` only removes high-confidence unused keys under an explicit `--prefix`; avoid broad cleanup because dynamic keys can be resolved at runtime.

## transparent-white.js

Convert white/near-white pixels to transparent in a PNG image.

Default target (in-place):

```bash
node scripts/transparent-white.js
```

Custom input/output/threshold:

```bash
node scripts/transparent-white.js <input> [output] [threshold]
```

- `input`: source PNG path
- `output`: destination PNG path (defaults to input path)
- `threshold`: 0-255, treats any pixel with RGB >= threshold as white (default: 245)

## Regenerate Tauri icons

The main icon source is `public/icon.png`. Regenerate platform icons with:

```bash
pnpm tauri icon "public/icon.png"
```

This updates the generated icons in the Tauri icon output directories.

## verify-design-system.mjs

Fast single-process static guard for the `DESIGN.md` / `web/styles/themeTokens.ts`
design-system rules. It uses only Node `fs` / `path`, has no dependencies, and
runs in well under 500 ms.

```bash
pnpm run test:design-system
# or
node scripts/verify-design-system.mjs
```

What it checks (`web/**` except `web/test/`):

- No raw `#hex` colors in `.less` / `.css` (pure white `#fff` / `#ffffff` and
  `var()` fallbacks allowed; skips `web/App.css` and `pluginTheme.less`).
- No `line-height: 1` on truncating rules (`white-space: nowrap` /
  `overflow: hidden` / `text-overflow: ellipsis`), except the whitelisted icon
  and glyph rules.
- No raw `font-family` stacks (skips `web/App.css`).
- No undefined CSS variables (`--color-text`, `--font-family-mono`) and no
  removed antd v5 selectors (`.ant-collapse-content*`, `.ant-select-selector`).
- No deprecated / hand-written base controls (`<Input.Search>`, antd
  `Segmented` imports, `.segmented*` classes in feature styles, and no new
  standalone antd `<Switch>`; `LEGACY_STANDALONE_SWITCH_FILES` only shrinks).
- Common-config / prompt modals use `STANDARD_FORM_MODAL_WIDTH` and `centered`;
  config-preview modals use `CONFIG_PREVIEW_MODAL_WIDTH` and `centered`.

The script runs an in-memory positive/negative self-test for every rule on each
invocation. It is part of the serial `pnpm test` chain and runs from
`.husky/pre-commit` only when staged changes touch `web/`.
