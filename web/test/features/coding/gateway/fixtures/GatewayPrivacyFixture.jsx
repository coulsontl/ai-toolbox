import { createRoot } from 'react-dom/client';
import { App, ConfigProvider, theme } from 'antd';
import { ShieldCheck } from 'lucide-react';
import i18n from '@/i18n';
import GatewayPrivacySettings from '@/features/coding/gateway/components/GatewayPrivacySettings';
import settingsStyles from '@/features/settings/pages/GatewaySettingsPanel.module.less';
import '@/App.css';

const parameters = new URLSearchParams(location.search);
const mode = parameters.get('theme') || 'light';
const resolvedTheme = mode === 'system' ? (matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light') : mode;
document.documentElement.dataset.theme = resolvedTheme;
await i18n.changeLanguage(parameters.get('language') || 'zh-CN');
const state = {
  runId: parameters.get('runId'), requests: [], failSave: false, failDownload: false, deferPreview: false,
  settings: {
    enabled: false,
    rules: { builtins: ['credentials', 'private_keys', 'passwords', 'connection_strings'], custom: [], allowlist: [] },
    actions: {},
    words: [],
    words_any_case: false,
    words_whole: false,
    keep_key_shape: false,
    notify_masked: false,
    model: { enabled: false, name: null },
    model_scores: {},
    route_to: null,
  },
  modelStatus: {
    model: 'astrlink-guard',
    revision: '7216b6a3b897ef903d4b1ba367ae6fb95b0fa5e4',
    state: 'absent',
    downloadedBytes: 0,
    totalBytes: 38958270,
    error: null,
    runtimeAvailable: true,
  },
  modelCatalog: {
    models: [
      {
        id: 'astrlink-guard',
        name: 'AstrLink Guard',
        source: 'builtin',
        pluginId: null,
        pluginName: null,
        state: 'absent',
        downloadedBytes: 0,
        totalBytes: 38958270,
        runtimeAvailable: true,
        path: null,
        error: null,
      },
      {
        id: 'plugin:demo:guard',
        name: 'Demo Guard',
        source: 'plugin',
        pluginId: 'demo',
        pluginName: 'Demo Plugin',
        state: 'ready',
        downloadedBytes: 0,
        totalBytes: 0,
        runtimeAvailable: false,
        path: '/fixture/plugins/demo/models/guard.onnx',
        error: null,
      },
    ],
    selected: null,
    errors: [],
  },
};
const presetModel = parameters.get('model');
if (presetModel) state.settings.model = { enabled: true, name: presetModel };
let pendingPreview;
const previewResult = text => ({
  redacted: 'fixture-placeholder',
  restored: text,
  detail: {
    matched_values: 1,
    restored_values: 1,
    rules: {},
    failed: false,
    log_redacted: false,
    hits: [{
      placeholder: '__AITB_PRIV_fixture__',
      kind: 'API_KEY',
      rule_id: 'credentials',
      by: 'rule',
      action: 'mask',
      preview: 'sk-…yz',
      original_len: 20,
    }],
    warned_values: 0,
    blocked: false,
  },
});
window.__TAURI_INTERNALS__ = {
  invoke: async (command, args) => {
    state.requests.push({ command, args: structuredClone(args) });
    if (command === 'proxy_gateway_get_privacy_settings') return structuredClone(state.settings);
    if (command === 'proxy_gateway_update_privacy_settings') {
      if (state.failSave) { state.failSave = false; throw new Error('Fixture save failed'); }
      if (args.update.rules?.custom.some(rule => !rule.name || !rule.pattern)) throw new Error('Fixture invalid rule');
      state.settings = { ...state.settings, ...structuredClone(args.update) };
      return structuredClone(state.settings);
    }
    if (command === 'proxy_gateway_preview_privacy' || command === 'proxy_gateway_preview_privacy_settings') {
      if (state.deferPreview) { state.deferPreview = false; return new Promise(resolve => { pendingPreview = resolve; }); }
      return previewResult(args.text);
    }
    if (command === 'proxy_gateway_get_privacy_model_status') return structuredClone(state.modelStatus);
    if (command === 'proxy_gateway_get_privacy_model_catalog') return structuredClone(state.modelCatalog);
    if (command === 'proxy_gateway_download_privacy_model') {
      if (state.failDownload) { state.failDownload = false; throw new Error('Fixture download failed'); }
      state.modelStatus = { ...state.modelStatus, state: 'ready', downloadedBytes: state.modelStatus.totalBytes, error: null };
      state.modelCatalog.models = state.modelCatalog.models.map(model => (
        model.id === 'astrlink-guard'
          ? { ...model, state: 'ready', downloadedBytes: model.totalBytes, error: null }
          : model
      ));
      return null;
    }
    throw new Error('Unexpected command: ' + command);
  },
};
const tick = () => new Promise(resolve => setTimeout(resolve, 40));
window.privacyFixture = {
  state,
  t(key, options) { return i18n.t(key, options); },
  async click(key) {
    const label = i18n.t(key);
    const selector = key.includes('.tabs.') ? '[role="tab"]' : 'button';
    const element = [...document.querySelectorAll(selector)].find(element => element.textContent.replace(/\s/g, '') === label.replace(/\s/g, '') && element.offsetParent !== null);
    if (!element) throw new Error('Missing control: ' + key);
    element.click(); await tick();
  },
  async input(selector, value) {
    const element = document.querySelector(selector);
    if (!element) throw new Error('Missing input: ' + selector);
    const prototype = element.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(prototype, 'value').set.call(element, value);
    element.dispatchEvent(new Event('input', { bubbles: true })); await tick();
  },
  async toggle() { document.querySelector('[aria-labelledby="gateway-privacy-toggle-label"]').click(); await tick(); },
  async toggleSwitch(id) {
    const element = document.querySelector('[aria-labelledby="' + id + '"]');
    if (!element) throw new Error('Missing switch: ' + id);
    element.click(); await tick();
  },
  async setAction(kind, action) {
    const row = [...document.querySelectorAll('[data-privacy-kind]')].find(element => element.dataset.privacyKind === kind);
    if (!row) throw new Error('Missing action row: ' + kind);
    const label = i18n.t('gateway.privacy.actions.' + action);
    const option = [...row.querySelectorAll('.ant-segmented-item')].find(element => element.textContent.trim() === label);
    if (!option) throw new Error('Missing action option: ' + action);
    option.click(); await tick();
  },
  async selectKind(key) {
    const input = document.querySelector('.ant-tabs-tabpane-active [role="combobox"]');
    input.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
    await tick();
    const option = [...document.querySelectorAll('.ant-select-item-option')].find(element => element.textContent === i18n.t(key));
    if (!option) throw new Error('Missing kind option: ' + key);
    option.click(); await tick();
  },
  async selectModel(name) {
    const input = document.querySelector('.ant-tabs-tabpane-active [role="combobox"]');
    if (!input) throw new Error('Missing model select');
    input.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
    await tick();
    const option = [...document.querySelectorAll('.ant-select-item-option')].find(element => element.textContent === name);
    if (!option) throw new Error('Missing model option: ' + name);
    option.click(); await tick();
  },
  async selectRegex() { await this.selectKind('gateway.privacy.regex'); },
  async resolvePreview() { pendingPreview(previewResult('stale-preview')); await tick(); },
};

createRoot(document.getElementById('root')).render(
  <ConfigProvider theme={{ algorithm: resolvedTheme === 'dark' ? theme.darkAlgorithm : theme.defaultAlgorithm }}>
    <App><main style={{ maxWidth: 620, margin: '24px auto', padding: 16 }}>
      <section className={settingsStyles.section}>
        <div className={settingsStyles.sectionHeader}>
          <span className={settingsStyles.sectionIcon}><ShieldCheck size={15} aria-hidden="true" /></span>
          <h3>{i18n.t('gateway.privacy.title')}</h3>
        </div>
        <div className={settingsStyles.sectionBody}><GatewayPrivacySettings running /></div>
      </section>
    </main></App>
  </ConfigProvider>,
);
