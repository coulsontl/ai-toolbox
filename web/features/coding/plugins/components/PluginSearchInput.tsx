import React from 'react';
import { useTranslation } from 'react-i18next';
import { AppSearchInput } from '@/components/common/AppInput';
import styles from './ChannelFacetedFilter.module.less';

export interface PluginSearchInputProps {
  value: string;
  onChange: (value: string) => void;
  placeholder: string;
  ariaLabel?: string;
  clearLabel?: string;
}

const PluginSearchInput: React.FC<PluginSearchInputProps> = ({
  value,
  onChange,
  placeholder,
  ariaLabel,
  clearLabel,
}) => {
  const { t } = useTranslation();
  const label = ariaLabel ?? placeholder;

  return (
    <AppSearchInput
      value={value}
      onChange={onChange}
      placeholder={placeholder}
      clearLabel={clearLabel ?? t('common.clearSearch')}
      ariaLabel={label}
      className={styles.searchBox}
    />
  );
};

export default PluginSearchInput;
