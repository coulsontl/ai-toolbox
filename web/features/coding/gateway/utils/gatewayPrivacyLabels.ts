import type { TFunction } from 'i18next';
import type { GatewayPrivacyAction } from '@/services/gatewayPrivacyApi';

/** Stable built-in category labels; custom categories fall back to their raw kind. */
export function privacyKindLabel(kind: string, t: TFunction): string {
  switch (kind) {
    case 'API_KEY': return t('gateway.privacy.kinds.apiKey');
    case 'TOKEN': return t('gateway.privacy.kinds.token');
    case 'PRIVATE_KEY': return t('gateway.privacy.kinds.privateKey');
    case 'PASSWORD': return t('gateway.privacy.kinds.password');
    case 'SECRET': return t('gateway.privacy.kinds.secret');
    case 'EMAIL': return t('gateway.privacy.kinds.email');
    case 'IP': return t('gateway.privacy.kinds.ip');
    case 'PHONE': return t('gateway.privacy.kinds.phone');
    case 'ID_CARD': return t('gateway.privacy.kinds.idCard');
    case 'BANK_CARD': return t('gateway.privacy.kinds.bankCard');
    case 'SSN': return t('gateway.privacy.kinds.ssn');
    case 'PASSPORT': return t('gateway.privacy.kinds.passport');
    case 'IBAN': return t('gateway.privacy.kinds.iban');
    case 'BIRTHDAY': return t('gateway.privacy.kinds.birthday');
    case 'MAC': return t('gateway.privacy.kinds.mac');
    case 'SERIAL': return t('gateway.privacy.kinds.serial');
    case 'USERNAME': return t('gateway.privacy.kinds.username');
    case 'HOSTNAME': return t('gateway.privacy.kinds.hostname');
    case 'BUCKET': return t('gateway.privacy.kinds.bucket');
    case 'TERM': return t('gateway.privacy.kinds.term');
    default: return kind;
  }
}

export function privacyActionLabel(action: GatewayPrivacyAction, t: TFunction): string {
  switch (action) {
    case 'warn': return t('gateway.privacy.actions.warn');
    case 'block': return t('gateway.privacy.actions.block');
    default: return t('gateway.privacy.actions.mask');
  }
}
