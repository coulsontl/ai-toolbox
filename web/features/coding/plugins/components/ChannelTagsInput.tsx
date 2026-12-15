import React from 'react';
import { Select } from 'antd';
import { normalizeChannelTags } from '../utils/customChannelHelpers';

interface ChannelTagsInputProps {
  value: string[];
  onChange: (nextTags: string[]) => void;
  /** Existing tags offered as autocomplete options; custom input stays allowed. */
  suggestions?: readonly string[];
  placeholder?: string;
  disabled?: boolean;
  loading?: boolean;
  ariaLabel?: string;
  className?: string;
}

const ChannelTagsInput: React.FC<ChannelTagsInputProps> = ({
  value,
  onChange,
  suggestions,
  placeholder,
  disabled = false,
  loading = false,
  ariaLabel,
  className,
}) => {
  const options = React.useMemo(
    () => normalizeChannelTags(suggestions).map((tag) => ({ value: tag, label: tag })),
    [suggestions],
  );

  return (
    <Select<string[]>
      mode="tags"
      allowClear
      maxTagCount="responsive"
      tokenSeparators={[',', '，']}
      value={value}
      options={options}
      placeholder={placeholder}
      disabled={disabled}
      loading={loading}
      aria-label={ariaLabel}
      className={className}
      onChange={(next) => onChange(normalizeChannelTags(next))}
    />
  );
};

export default ChannelTagsInput;
