import React from 'react';
import { Alert, Checkbox } from 'antd';
import { ShieldOff } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import ProviderConfigCollapse from '@/features/coding/shared/providerConfig/ProviderConfigCollapse';

interface SkipPrivacySectionProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
}

/**
 * Provider-level privacy opt-out, rendered as a standalone collapse like the
 * other gateway-owned sections.
 *
 * The warning stays visible in both states so the semantics are readable
 * before enabling it. It states all three facts the runtime guarantees:
 * this provider receives raw text, request details stop storing bodies and
 * headers, and `block` rules still take precedence.
 */
const SkipPrivacySection: React.FC<SkipPrivacySectionProps> = ({ checked, onChange }) => {
  const { t } = useTranslation();
  const [expanded, setExpanded] = React.useState(false);

  React.useEffect(() => {
    if (checked) {
      setExpanded(true);
    }
  }, [checked]);

  return (
    <ProviderConfigCollapse
      title={t('providerSkipPrivacy.title')}
      expanded={expanded}
      onExpandedChange={setExpanded}
      icon={<ShieldOff />}
    >
      <Checkbox checked={checked} onChange={(event) => onChange(event.target.checked)}>
        {t('providerSkipPrivacy.label')}
      </Checkbox>
      <Alert type="warning" showIcon title={t('providerSkipPrivacy.warning')} />
    </ProviderConfigCollapse>
  );
};

export default SkipPrivacySection;
