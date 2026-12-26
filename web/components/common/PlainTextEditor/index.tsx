import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import MonacoEditor from 'react-monaco-editor';
import type { editor } from 'monaco-editor';
// Register the Monarch tokenizers used by text previews and script editing.
// `basic-languages/*.contribution` registers the language and lazily loads its
// tokenizer (a few KB, runs on the main thread, no worker). Never import
// `monaco-editor` itself here: the `editor.main` entry pulls in
// css/html/typescript and the ~8.7 MB `ts.worker` bundle.
import 'monaco-editor/esm/vs/basic-languages/javascript/javascript.contribution';
import 'monaco-editor/esm/vs/basic-languages/markdown/markdown.contribution';
import 'monaco-editor/esm/vs/basic-languages/yaml/yaml.contribution';
import MarkdownPreview from '@/components/common/MarkdownPreview';
import { useThemeStore } from '@/stores/themeStore';

export interface PlainTextEditorProps {
  /** Text content to display. */
  value: string;
  /** Whether the editor is read-only. */
  readOnly?: boolean;
  /**
   * Monaco language id. Defaults to `plaintext`; use `yaml` or `markdown` for
   * file previews, or `javascript` for script editing.
   */
  language?: string;
  /** Editor height. Accepts numbers or CSS strings like `calc(...)`. */
  height?: number | string;
  /**
   * Stretch the editor to the remaining height of a height-constrained flex
   * parent instead of using a fixed pixel height. The caller must place it in
   * a column flex container with `flex: 1; min-height: 0`.
   */
  fillHeight?: boolean;
  /** Callback when content changes (editable mode only). */
  onChange?: (value: string) => void;
  /** Callback when the editor loses focus, with the current text. */
  onBlur?: (value: string) => void;
  /** Additional CSS class name. */
  className?: string;
}

/**
 * A lightweight Monaco editor for plain-text / YAML / Markdown source preview.
 * Unlike JsonEditor or TomlEditor it does not strictly validate the content; it
 * is intended for read-only file previews where showing the original text is
 * more important than format validation. With `readOnly={false}` it doubles as
 * a small script editor.
 */
const PlainTextEditor: React.FC<PlainTextEditorProps> = ({
  value,
  readOnly = true,
  language = 'plaintext',
  height = 300,
  fillHeight = false,
  onChange,
  onBlur,
  className,
}) => {
  const { resolvedTheme } = useThemeStore();
  const editorRef = useRef<editor.IStandaloneCodeEditor | null>(null);
  const isUserEditingRef = useRef(false);
  // `editor.setValue()` fires Monaco's change event, which react-monaco-editor
  // forwards to `onChange`. Suppress that pass so an external value reset is
  // not reported to the consumer as a user edit (e.g. it must not mark the
  // task script dirty right after "sync code to visual").
  const isApplyingExternalValueRef = useRef(false);
  const readOnlyRef = useRef(readOnly);
  readOnlyRef.current = readOnly;
  // Monaco calls `editorDidMount` once, so focus/blur listeners registered there
  // would keep the first render's callbacks forever. Forward the latest props
  // through refs instead (same rule as `MarkdownEditor`, issue #406).
  const onBlurRef = useRef(onBlur);
  onBlurRef.current = onBlur;

  const [editorContent, setEditorContent] = useState(value);

  const handleEditorDidMount = useCallback((editorInstance: editor.IStandaloneCodeEditor) => {
    editorRef.current = editorInstance;

    editorInstance.onDidFocusEditorText(() => {
      isUserEditingRef.current = true;
      if (!readOnlyRef.current) {
        editorInstance.updateOptions({ renderLineHighlight: 'line' });
      }
    });

    editorInstance.onDidBlurEditorText(() => {
      isUserEditingRef.current = false;
      if (!readOnlyRef.current) {
        editorInstance.updateOptions({ renderLineHighlight: 'none' });
      }
      onBlurRef.current?.(editorInstance.getValue());
    });
  }, []);

  const handleChange = useCallback((newValue: string) => {
    if (isApplyingExternalValueRef.current) {
      return;
    }
    setEditorContent(newValue);
    onChange?.(newValue);
  }, [onChange]);

  useEffect(() => {
    if (editorContent === value) {
      return;
    }
    // While the user is typing in an editable editor, do not push an external
    // `value` back into the model: it would reset the cursor and undo stack.
    // Switching scripts/templates happens outside the editor (losing focus) or
    // unmounts it, so the new content still syncs.
    if (!readOnly && isUserEditingRef.current) {
      return;
    }
    setEditorContent(value);
    if (editorRef.current && editorRef.current.getValue() !== value) {
      isApplyingExternalValueRef.current = true;
      try {
        editorRef.current.setValue(value);
      } finally {
        isApplyingExternalValueRef.current = false;
      }
    }
  }, [editorContent, readOnly, value]);

  // Keep the options identity stable across value changes: react-monaco-editor
  // re-applies `options` whenever the reference changes, which would reset the
  // focus-time `renderLineHighlight: 'line'` on every keystroke.
  const options = useMemo<editor.IStandaloneEditorConstructionOptions>(() => ({
    readOnly,
    minimap: { enabled: false },
    lineNumbers: 'on',
    lineNumbersMinChars: 3,
    scrollBeyondLastLine: false,
    wordWrap: 'on',
    automaticLayout: true,
    fontSize: 13,
    tabSize: 2,
    renderLineHighlight: 'none',
    scrollbar: {
      vertical: 'auto',
      horizontal: 'auto',
      verticalScrollbarSize: 8,
      horizontalScrollbarSize: 8,
    },
    padding: { top: 8, bottom: 8 },
    folding: true,
    lineDecorationsWidth: 8,
  }), [readOnly]);

  const wrapperStyle: React.CSSProperties | undefined = fillHeight
    ? {
      display: 'flex',
      flex: '1 1 auto',
      flexDirection: 'column',
      minHeight: 0,
    }
    : { height };

  const containerStyle: React.CSSProperties = {
    ...(fillHeight
      ? {
        display: 'flex',
        flex: '1 1 auto',
        flexDirection: 'column',
        minHeight: 0,
      }
      : { height: '100%' }),
    border: '1px solid var(--color-border)',
    borderRadius: 6,
    overflow: 'hidden',
  };

  // Markdown previews are read-only reference content: render the formatted
  // document instead of raw Markdown source.
  if (readOnly && language === 'markdown') {
    return (
      <div className={className} style={wrapperStyle}>
        <div
          style={{
            ...containerStyle,
            height: '100%',
            overflowY: 'auto',
            padding: '8px 12px',
          }}
        >
          <MarkdownPreview content={value} />
        </div>
      </div>
    );
  }

  return (
    <div className={className} style={wrapperStyle}>
      <div style={containerStyle}>
        <MonacoEditor
          width="100%"
          height={fillHeight ? '100%' : height}
          language={language}
          theme={resolvedTheme === 'dark' ? 'vs-dark' : 'vs'}
          value={editorContent}
          onChange={handleChange}
          editorDidMount={handleEditorDidMount}
          options={options}
        />
      </div>
    </div>
  );
};

export default PlainTextEditor;
