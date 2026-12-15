import React from 'react';
import { Input } from 'antd';
import { Search } from 'lucide-react';
import styles from './ChannelFacetedFilter.module.less';

export interface PluginSearchInputProps {
  value: string;
  onChange: (value: string) => void;
  placeholder: string;
  ariaLabel?: string;
}

const PluginSearchInput: React.FC<PluginSearchInputProps> = ({
  value,
  onChange,
  placeholder,
  ariaLabel,
}) => {
  const label = ariaLabel ?? placeholder;

  const handleKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (event.key !== 'Escape' || value === '') {
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    onChange('');
  };

  return (
    <div className={styles.searchBox}>
      <Input
        size="small"
        allowClear
        value={value}
        onChange={(event) => onChange(event.target.value)}
        prefix={<Search size={13} aria-hidden="true" />}
        placeholder={placeholder}
        aria-label={label}
        onKeyDown={handleKeyDown}
      />
    </div>
  );
};

export default PluginSearchInput;
