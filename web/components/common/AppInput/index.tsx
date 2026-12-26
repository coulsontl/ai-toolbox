import React from 'react';
import { Search, X } from 'lucide-react';
import styles from './AppInput.module.less';

export type AppInputSize = 'sm' | 'md';

export interface AppInputProps
  extends Omit<React.InputHTMLAttributes<HTMLInputElement>, 'size' | 'prefix'> {
  /** `sm` is 26px / 12px; `md` is 28px / 12.5px. */
  size?: AppInputSize;
  prefix?: React.ReactNode;
  suffix?: React.ReactNode;
  allowClear?: boolean;
  clearLabel?: string;
  onClear?: () => void;
  invalid?: boolean;
  block?: boolean;
}

export interface AppSearchInputProps {
  value: string;
  onChange: (value: string) => void;
  onKeyDown?: React.KeyboardEventHandler<HTMLInputElement>;
  placeholder?: string;
  clearLabel?: string;
  ariaLabel?: string;
  disabled?: boolean;
  /** Defaults to the compact toolbar `sm` scale. */
  size?: AppInputSize;
  className?: string;
  style?: React.CSSProperties;
}

const joinClassNames = (...classNames: Array<string | false | null | undefined>) =>
  classNames.filter(Boolean).join(' ');

const hasText = (value: unknown) =>
  value !== undefined && value !== null && String(value).length > 0;

function setNativeInputValue(input: HTMLInputElement, nextValue: string) {
  const valueSetter = Object.getOwnPropertyDescriptor(
    HTMLInputElement.prototype,
    'value',
  )?.set;

  if (valueSetter) {
    valueSetter.call(input, nextValue);
  } else {
    input.value = nextValue;
  }

  input.dispatchEvent(new Event('input', { bubbles: true }));
}

/**
 * Compact input shared by toolbars, setting rows and filters.
 *
 * The focus ring and invalid state live on the wrapper so prefix/suffix and
 * the clear action stay inside the same border. Clear writes through the
 * native value setter and dispatches an `input` event, so React's `onChange`
 * fires for both controlled and uncontrolled consumers.
 */
export const AppInput = React.forwardRef<HTMLInputElement, AppInputProps>(
  (
    {
      size = 'md',
      prefix,
      suffix,
      allowClear = false,
      clearLabel,
      onClear,
      invalid = false,
      block = false,
      disabled = false,
      readOnly = false,
      value,
      defaultValue,
      onChange,
      type = 'text',
      className,
      style,
      ...rest
    },
    ref,
  ) => {
    const inputRef = React.useRef<HTMLInputElement | null>(null);
    const isControlled = value !== undefined;
    const [uncontrolledHasValue, setUncontrolledHasValue] = React.useState(
      () => hasText(defaultValue),
    );

    const setInputRef = React.useCallback(
      (node: HTMLInputElement | null) => {
        inputRef.current = node;
        if (typeof ref === 'function') {
          ref(node);
        } else if (ref) {
          ref.current = node;
        }
      },
      [ref],
    );

    const handleChange = (event: React.ChangeEvent<HTMLInputElement>) => {
      if (!isControlled) {
        setUncontrolledHasValue(event.target.value.length > 0);
      }
      onChange?.(event);
    };

    const handleClear = () => {
      // Let the consumer reset composition state before the synthetic input
      // event is dispatched, so a guarded search input emits the final ''.
      onClear?.();

      const input = inputRef.current;
      if (input) {
        setNativeInputValue(input, '');
        input.focus();
      }

      if (!isControlled) {
        setUncontrolledHasValue(false);
      }
    };

    const showClearButton =
      allowClear
      && !disabled
      && !readOnly
      && (isControlled ? hasText(value) : uncontrolledHasValue);

    return (
      <div
        className={joinClassNames(
          styles.field,
          size === 'sm' ? styles.sm : styles.md,
          block && styles.block,
          disabled && styles.disabled,
          invalid && styles.invalid,
          className,
        )}
        style={style}
      >
        {prefix ? <span className={styles.affix}>{prefix}</span> : null}
        <input
          ref={setInputRef}
          {...rest}
          type={type}
          value={value}
          defaultValue={defaultValue}
          disabled={disabled}
          readOnly={readOnly}
          aria-invalid={invalid || undefined}
          className={styles.input}
          onChange={handleChange}
        />
        {suffix ? <span className={styles.affix}>{suffix}</span> : null}
        {showClearButton ? (
          <button
            type="button"
            className={styles.clearButton}
            aria-label={clearLabel ?? 'Clear'}
            onClick={handleClear}
          >
            <X size={12} strokeWidth={2} aria-hidden="true" />
          </button>
        ) : null}
      </div>
    );
  },
);

AppInput.displayName = 'AppInput';

/**
 * Compact toolbar search input with a built-in 14px search icon, clear action
 * and a lightweight IME composition guard. While a composition is in flight it
 * mirrors the DOM value locally and withholds `onChange`; the committed text is
 * emitted exactly once on `compositionend` (trailing native `input` events for
 * the same value are deduplicated). `Escape` clears a non-empty value unless
 * the caller's `onKeyDown` prevents it.
 */
export function AppSearchInput({
  value,
  onChange,
  onKeyDown,
  placeholder,
  clearLabel,
  ariaLabel,
  disabled = false,
  size = 'sm',
  className,
  style,
}: AppSearchInputProps) {
  const composingRef = React.useRef(false);
  const lastEmittedRef = React.useRef(value);
  const [mirroredValue, setMirroredValue] = React.useState<string | null>(null);
  const displayedValue = mirroredValue ?? value;

  React.useEffect(() => {
    if (!composingRef.current) {
      lastEmittedRef.current = value;
    }
  }, [value]);

  const emitChange = (nextValue: string) => {
    if (nextValue === lastEmittedRef.current) {
      return;
    }
    lastEmittedRef.current = nextValue;
    onChange(nextValue);
  };

  const handleChange = (event: React.ChangeEvent<HTMLInputElement>) => {
    const nextValue = event.target.value;
    if (composingRef.current) {
      setMirroredValue(nextValue);
      return;
    }
    setMirroredValue(null);
    emitChange(nextValue);
  };

  const handleCompositionStart = (event: React.CompositionEvent<HTMLInputElement>) => {
    composingRef.current = true;
    setMirroredValue(event.currentTarget.value);
  };

  const handleCompositionEnd = (event: React.CompositionEvent<HTMLInputElement>) => {
    composingRef.current = false;
    const nextValue = event.currentTarget.value;
    setMirroredValue(null);
    emitChange(nextValue);
  };

  const handleClear = () => {
    composingRef.current = false;
    setMirroredValue(null);
  };

  const handleKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    onKeyDown?.(event);
    if (event.defaultPrevented) {
      return;
    }
    if (event.key !== 'Escape' || displayedValue.length === 0) {
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    composingRef.current = false;
    setMirroredValue(null);
    lastEmittedRef.current = '';
    onChange('');
  };

  return (
    <AppInput
      size={size}
      value={displayedValue}
      onChange={handleChange}
      onKeyDown={handleKeyDown}
      onCompositionStart={handleCompositionStart}
      onCompositionEnd={handleCompositionEnd}
      prefix={<Search size={14} aria-hidden="true" />}
      allowClear
      clearLabel={clearLabel}
      onClear={handleClear}
      placeholder={placeholder}
      aria-label={ariaLabel}
      disabled={disabled}
      className={className}
      style={style}
    />
  );
}

export default AppInput;
