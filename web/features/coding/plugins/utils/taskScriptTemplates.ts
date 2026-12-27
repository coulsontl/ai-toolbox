/**
 * Starter templates and pure serialization helpers for the single-file task
 * script editor.
 *
 * The backend is the source of truth for parsing and validation; these helpers
 * only build shareable files in the exact same header shape so the visual form
 * and the Monaco code tab stay in sync without a round trip on every keystroke.
 */

import type { PluginTaskScript } from '@/services';

const HEADER_MARKER = '@ai-toolbox-task-plugin';
const DEFAULT_SCHEDULE = { kind: 'cron', expr: '0 9 * * *' } as const;

const newSuffix = (): string => Date.now().toString(36);

/** Starter body used by a blank script and by "has unsaved content" checks. */
export const BLANK_TASK_SCRIPT_BODY = `// 定时入口：每次任务触发时执行
export async function onSchedule(ctx) {
  ctx.log('任务已触发');
  return { message: '任务已完成', status: {} };
}

// 按钮入口：处理表单里的自定义按钮
export async function onAction(action, ctx) {
  return { message: '已处理动作：' + action, status: {} };
}
`;

/** Minimal starter script so a brand-new editor can preview right away. */
export const createBlankTaskScript = (): PluginTaskScript => ({
  id: `task-${newSuffix()}`,
  name: '',
  description: '',
  version: '0.1.0',
  enabled: true,
  icon: '',
  defaultSchedule: { ...DEFAULT_SCHEDULE },
  defaultTimeoutSecs: 60,
  domains: [],
  declaresNotify: false,
  declaresCaptcha: false,
  notifyAllowed: true,
  fields: [],
  actions: [],
  statusFields: [],
  scriptBody: BLANK_TASK_SCRIPT_BODY,
});

/**
 * Password / SMS login with a daily check-in, a conditional form and both
 * inline ("send code") and footer actions.
 */
export const createLoginCheckinTemplate = (): PluginTaskScript => ({
  id: `login-checkin-${newSuffix()}`,
  name: '账密登录与定时签到',
  description: '通过表单登录并保存凭证，随后按计划每日自动签到；验证码登录与运行结果通知可按需启用。',
  version: '0.1.0',
  enabled: true,
  icon: '',
  defaultSchedule: { kind: 'cron', expr: '0 9 * * *' },
  defaultTimeoutSecs: 30,
  domains: ['httpbin.org'],
  declaresNotify: true,
  declaresCaptcha: false,
  notifyAllowed: true,
  fields: [
    {
      key: 'loginMode',
      label: '登录方式',
      type: 'segmented',
      defaultValue: 'password',
      group: 'basic',
      options: [
        { value: 'password', label: '账号密码' },
        { value: 'sms', label: '短信验证码' },
      ],
    },
    {
      key: 'account',
      label: '账号 / 邮箱',
      type: 'text',
      placeholder: '输入登录账号',
      required: true,
      group: 'basic',
      when: { key: 'loginMode', equals: 'password' },
    },
    {
      key: 'password',
      label: '登录密码',
      type: 'password',
      secret: true,
      placeholder: '加密保存，不随脚本导出',
      required: true,
      group: 'basic',
      when: { key: 'loginMode', equals: 'password' },
    },
    {
      key: 'phone',
      label: '手机号',
      type: 'text',
      placeholder: '输入接收验证码的手机号',
      required: true,
      group: 'basic',
      when: { key: 'loginMode', equals: 'sms' },
    },
    {
      key: 'smsCode',
      label: '短信验证码',
      type: 'text',
      placeholder: '点击右侧按钮获取后填写',
      required: true,
      group: 'basic',
      when: { key: 'loginMode', equals: 'sms' },
    },
    {
      key: 'notifyOnSuccess',
      label: '签到成功后发送通知',
      type: 'switch',
      defaultValue: false,
      group: 'advanced',
    },
  ],
  actions: [
    {
      id: 'send_sms_code',
      label: '发送验证码',
      variant: 'outline',
      placement: 'inline',
      attachToField: 'smsCode',
      cooldownSeconds: 60,
    },
    { id: 'login', label: '登录并保存凭证', variant: 'default', placement: 'footer' },
    { id: 'check', label: '检测当前状态', variant: 'outline', placement: 'footer' },
    {
      id: 'logout',
      label: '清除登录态',
      variant: 'destructive',
      placement: 'footer',
      confirm: '确认清除当前任务保存的登录凭证？',
    },
  ],
  statusFields: [
    { key: 'authState', label: '登录状态' },
    { key: 'lastCheckin', label: '最近签到' },
  ],
  scriptBody: `// 按钮入口：发送验证码、登录、检测状态、退出登录
export async function onAction(action, ctx) {
  if (action === 'send_sms_code') {
    if (!ctx.form.phone) throw new Error('请先填写手机号');
    await ctx.http.postJson('https://httpbin.org/post', {
      phone: ctx.form.phone,
      scene: 'login',
    });
    return { message: '验证码已发送，请查收短信', level: 'success', status: { authState: '待验证' } };
  }
  if (action === 'login') {
    const isSms = ctx.form.loginMode === 'sms';
    const credential = isSms ? ctx.form.smsCode : ctx.form.password;
    if (!credential) throw new Error(isSms ? '请先填写短信验证码' : '请先填写登录密码');
    const res = await ctx.http.postJson('https://httpbin.org/post', {
      mode: isSms ? 'sms' : 'password',
      account: isSms ? ctx.form.phone : ctx.form.account,
      digest: ctx.crypto.sha256(String(credential)),
    });
    const token = ctx.crypto
      .sha256(String(res.origin || '') + ':' + Date.now())
      .slice(0, 24);
    await ctx.storage.set('token', token);
    ctx.log('登录成功，token 前缀 ' + token.slice(0, 6));
    return {
      message: '登录成功，凭证已加密保存',
      level: 'success',
      status: { authState: '已登录', lastCheckin: '尚未签到' },
    };
  }
  if (action === 'check') {
    const token = await ctx.storage.get('token');
    return {
      message: token ? '当前存在有效凭证' : '尚未登录，请先点击登录',
      level: token ? 'success' : 'warning',
      status: { authState: token ? '已登录' : '未登录' },
    };
  }
  if (action === 'logout') {
    await ctx.storage.delete('token');
    return { message: '已清除登录凭证', level: 'info', status: { authState: '未登录' } };
  }
}

// 定时入口：携带已保存凭证执行每日签到
export async function onSchedule(ctx) {
  const token = await ctx.storage.get('token');
  if (!token) {
    await ctx.notify.send('签到失败', '登录凭证缺失，请重新登录');
    throw new Error('尚未登录，请先配置账号并点击登录');
  }
  const res = await ctx.http.get('https://httpbin.org/get', {
    headers: { Authorization: 'Bearer ' + token },
  });
  ctx.log('定时签到完成，HTTP ' + res.status);
  if (ctx.form.notifyOnSuccess) {
    await ctx.notify.send('定时签到成功', '今日签到已完成');
  }
  return {
    message: '今日签到完成',
    status: { authState: '已登录', lastCheckin: new Date().toLocaleTimeString() },
  };
}
`,
});

/** Web page change watcher using http, sha256, storage and notifications. */
export const createWebWatchTemplate = (): PluginTaskScript => ({
  id: `web-watch-${newSuffix()}`,
  name: '网页变动监控通知',
  description: '定时拉取目标页面，命中关键词或内容发生变化时发送通知；可随时抓取测试并重置变更基线。',
  version: '0.1.0',
  enabled: true,
  icon: '',
  defaultSchedule: { kind: 'cron', expr: '*/30 * * * *' },
  defaultTimeoutSecs: 30,
  domains: ['httpbin.org'],
  declaresNotify: true,
  declaresCaptcha: false,
  notifyAllowed: true,
  fields: [
    {
      key: 'targetUrl',
      label: '目标地址',
      type: 'text',
      placeholder: 'https://httpbin.org/json',
      defaultValue: 'https://httpbin.org/json',
      required: true,
      group: 'basic',
    },
    {
      key: 'keyword',
      label: '关注关键词',
      type: 'text',
      placeholder: '输入要检测的文字',
      defaultValue: 'slideshow',
      required: true,
      group: 'basic',
    },
    {
      key: 'onlyOnChange',
      label: '仅在状态变化时推送',
      type: 'switch',
      defaultValue: true,
      group: 'basic',
    },
  ],
  actions: [
    { id: 'check_now', label: '立即抓取测试', variant: 'default', placement: 'footer' },
    { id: 'reset_hash', label: '重置变更基线', variant: 'outline', placement: 'footer' },
  ],
  statusFields: [
    { key: 'matchState', label: '检测结果' },
    { key: 'lastChecked', label: '最近检测' },
  ],
  scriptBody: `// 按钮入口：立即抓取；reset_hash 清空上一轮内容指纹
export async function onAction(action, ctx) {
  if (action === 'reset_hash') {
    await ctx.storage.delete('last_hash');
    return { message: '已重置变更基线，下次运行将重新记录', level: 'info', status: { matchState: '基线已重置' } };
  }
  return onSchedule(ctx);
}

// 定时入口：抓取页面、比对内容指纹并发送通知
export async function onSchedule(ctx) {
  const url = String(ctx.form.targetUrl || '').trim();
  if (!url) throw new Error('请先填写目标地址');
  const text = await ctx.http.getText(url);
  const hash = ctx.crypto.sha256(text);
  const previous = await ctx.storage.get('last_hash');
  const keyword = String(ctx.form.keyword || '').trim();
  const hit = keyword ? text.includes(keyword) : false;
  const changed = previous !== null && previous !== hash;
  ctx.log(
    '抓取 ' + text.length + ' 字符，命中关键词：' + (hit ? '是' : '否') +
      '，内容变化：' + (changed ? '是' : '否'),
  );
  if (hit && (ctx.form.onlyOnChange !== true || changed || previous === null)) {
    await ctx.notify.send('网页监控提醒', '页面命中关键词：' + keyword);
  }
  await ctx.storage.set('last_hash', hash);
  return {
    message: hit ? '已命中关键词' : '暂未命中关键词',
    status: {
      matchState: hit ? '已命中' : '未命中',
      lastChecked: new Date().toLocaleTimeString(),
    },
  };
}
`,
});

/**
 * Render the visual draft as a complete shareable single file.
 *
 * The header mirrors `serialize_single_file` in the Rust backend: it carries
 * only the declared shape (never saved values, secrets or runtime state).
 */
export const serializeTaskScriptHeader = (script: PluginTaskScript): string => {
  const header = {
    id: script.id,
    name: script.name,
    version: script.version ?? '0.1.0',
    description: script.description ?? '',
    icon: script.icon ?? '',
    defaultSchedule: script.defaultSchedule ?? { ...DEFAULT_SCHEDULE },
    defaultTimeoutSecs: script.defaultTimeoutSecs ?? 60,
    permissions: {
      domains: script.domains ?? [],
      notify: script.declaresNotify === true,
      captcha: script.declaresCaptcha === true,
    },
    fields: script.fields ?? [],
    actions: script.actions ?? [],
    statusFields: script.statusFields ?? [],
  };
  const body = (script.scriptBody ?? '').trimStart();
  return `/* ${HEADER_MARKER}\n${JSON.stringify(header, null, 2)}\n*/\n\n${body}`;
};

/** Split comma / Chinese comma / whitespace separated domains, dedupe, lowercase. */
export const parseScriptDomainsInput = (raw: string): string[] => {
  const seen = new Set<string>();
  for (const part of raw.split(/[\s,，]+/)) {
    const normalized = part.trim().toLowerCase();
    if (normalized) seen.add(normalized);
  }
  return [...seen];
};
