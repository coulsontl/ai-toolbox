import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { writeFile } from 'node:fs/promises';
import path from 'node:path';

export async function verifyGatewayPrivacy({ send, evaluate, baseUrl, artifactRoot }) {
  const checks = [];
  const delay = milliseconds => new Promise(resolve => setTimeout(resolve, milliseconds));
  const check = (name, actual, expected = true) => { assert.deepEqual(actual, expected, name); checks.push(name); console.log('PASS ' + name); };
  const waitFor = async expression => {
    for (let attempt = 0; attempt < 150; attempt++) { if (await evaluate(expression)) return; await delay(50); }
    throw new Error('Timed out: ' + expression);
  };
  const open = async (parameters = '') => {
    const runId = randomUUID();
    await send('Page.navigate', { url: baseUrl + '/?' + parameters + '&runId=' + runId });
    await waitFor('window.privacyFixture?.state.runId === ' + JSON.stringify(runId) + ' && !document.querySelector("[aria-labelledby=gateway-privacy-toggle-label]")?.disabled');
    await delay(100);
  };
  const action = expression => evaluate('privacyFixture.' + expression);
  const click = key => action('click(' + JSON.stringify(key) + ')');
  const input = (selector, text) => action('input(' + JSON.stringify(selector) + ',' + JSON.stringify(text) + ')');
  const settleAnimations = () => evaluate('Promise.all(document.getAnimations().filter(animation => animation.effect?.getTiming().iterations !== Infinity).map(animation => animation.finished.catch(() => {})))');
  const selectedOptionFits = () => evaluate('(() => { const selected = document.querySelector(".ant-modal .ant-select-content"); return !!selected && selected.scrollWidth <= selected.clientWidth; })()');
  const screenshotSettings = async name => {
    const clip = await evaluate('(() => { const rect = document.querySelector("main section").getBoundingClientRect(); return {x:rect.x-4,y:rect.y-4,width:rect.width+8,height:rect.height+8,scale:2}; })()');
    const { data } = await send('Page.captureScreenshot', { format: 'png', clip });
    await writeFile(path.join(artifactRoot, name + '.png'), Buffer.from(data, 'base64'));
  };

  await open();
  check('protection starts disabled', await action('state.settings.enabled'), false);
  await click('gateway.privacy.manage');
  await click('gateway.privacy.tabs.builtins');
  await action('toggleSwitch("privacy-builtin-credentials")');
  check('key shape stays editable when the credentials rule is off', await evaluate('!document.querySelector("[aria-labelledby=privacy-keep-key-shape]").disabled'));
  await action('toggleSwitch("privacy-builtin-credentials")');
  await action('toggleSwitch("privacy-keep-key-shape")');
  check('key shape preference toggles in the built-in section', await evaluate('document.querySelector("[aria-labelledby=privacy-keep-key-shape]").getAttribute("aria-checked") === "true"'));
  await action('toggleSwitch("privacy-builtin-phone")');
  check('personal builtin toggles in the built-in section', await evaluate('document.querySelector("[aria-labelledby=privacy-builtin-phone]").getAttribute("aria-checked") === "true"'));
  await click('gateway.privacy.tabs.allowlist');
  await input('.ant-tabs-tabpane-active textarea', 'first\n');
  check('editing the allowlist preserves the trailing newline', await evaluate('document.querySelector(".ant-tabs-tabpane-active textarea").value'), 'first\n');
  await input('.ant-tabs-tabpane-active textarea', 'first\n second ');
  await click('gateway.privacy.tabs.test');
  await input('.ant-tabs-tabpane-active textarea', 'sensitive test text');
  await action('state.deferPreview = true');
  await click('gateway.privacy.testRun');
  await input('.ant-tabs-tabpane-active textarea', 'new input');
  await action('resolvePreview()');
  check('late preview results cannot overwrite newer input', await evaluate('!document.body.textContent.includes("stale-preview")'));
  await click('gateway.privacy.testRun');
  check('local testing does not save or enable protection', await action('state.settings.enabled'), false);
  check('preview uses the settings preview command', await action('state.requests.some(request => request.command === "proxy_gateway_preview_privacy_settings")'));
  check('preview renders hit details', await evaluate('document.body.textContent.includes("API_KEY") && document.body.textContent.includes("sk-…yz")'));

  await click('gateway.privacy.tabs.custom');
  await click('gateway.privacy.addRule');
  check('new custom rules default to the CUSTOM category', await evaluate('document.querySelector(".ant-tabs-tabpane-active input[placeholder=CUSTOM]").value'), 'CUSTOM');
  await click('gateway.privacy.save');
  check('invalid save keeps the editor and shows an inline error', await evaluate('!!document.querySelector(".ant-modal [role=alert]")'));
  await input('.ant-tabs-tabpane-active input[placeholder]', 'Local secret');
  await input('.ant-tabs-tabpane-active textarea', 'literal-secret');
  await action('selectKind("gateway.privacy.prefix")');

  await click('gateway.privacy.tabs.actions');
  await action('setAction("API_KEY", "block")');
  await action('toggleSwitch("privacy-notify-masked")');
  check('notification preference toggles in the action section', await evaluate('document.querySelector("[aria-labelledby=privacy-notify-masked]").getAttribute("aria-checked") === "true"'));

  await click('gateway.privacy.tabs.words');
  await input('.ant-tabs-tabpane-active input[placeholder]', 'project-codename');
  await click('gateway.privacy.words.add');
  await action('toggleSwitch("privacy-words-any-case")');
  await action('toggleSwitch("privacy-words-whole")');
  check('added words are listed', await evaluate('document.querySelector(".ant-tabs-tabpane-active").textContent.includes("project-codename")'));

  await click('gateway.privacy.tabs.model');
  const absentLabel = await action('t("gateway.privacy.model.status.absent")');
  const modelNameLabel = await action('t("gateway.privacy.model.astrlinkName")');
  await waitFor('document.querySelector(".ant-tabs-tabpane-active")?.textContent.includes(' + JSON.stringify(absentLabel) + ')');
  check('model section reports the built-in model as not downloaded', await evaluate('document.querySelector(".ant-tabs-tabpane-active").textContent.includes(' + JSON.stringify(absentLabel) + ')'));
  check('model section shows the built-in model name', await evaluate('document.querySelector(".ant-tabs-tabpane-active").textContent.includes(' + JSON.stringify(modelNameLabel) + ')'));
  await action('toggleSwitch("privacy-model-enable")');
  check('model section can enable the local model', await evaluate('document.querySelector("[aria-labelledby=privacy-model-enable]").getAttribute("aria-checked") === "true"'));
  const downloadLabel = await action('t("gateway.privacy.model.download")');
  await action('selectModel("Demo Guard")');
  check('selecting a plugin model shows its plugin and weights path', await evaluate('document.querySelector(".ant-tabs-tabpane-active").textContent.includes("Demo Plugin") && document.querySelector(".ant-tabs-tabpane-active").textContent.includes("/fixture/plugins/demo/models/guard.onnx")'));
  check('plugin models do not offer a download button', await evaluate('![...document.querySelectorAll(".ant-tabs-tabpane-active button")].some(element => element.textContent.trim() === ' + JSON.stringify(downloadLabel) + ')'));
  const notWiredLabel = await action('t("gateway.privacy.model.pluginNotWired")');
  check('plugin models warn that requests fall back to rules', await evaluate('document.querySelector(".ant-tabs-tabpane-active").textContent.includes(' + JSON.stringify(notWiredLabel) + ')'));
  await evaluate('document.querySelector(".ant-tabs-tabpane-active .ant-slider").scrollIntoView({ block: "center" })');
  const slider = await evaluate('(() => { const rect = document.querySelector(".ant-tabs-tabpane-active .ant-slider").getBoundingClientRect(); return { x: rect.x, y: rect.y, width: rect.width, height: rect.height }; })()');
  const sliderClick = { x: slider.x + slider.width * 0.8, y: slider.y + slider.height / 2, button: 'left', clickCount: 1 };
  await send('Input.dispatchMouseEvent', { type: 'mousePressed', ...sliderClick });
  await send('Input.dispatchMouseEvent', { type: 'mouseReleased', ...sliderClick });
  await delay(150);
  const modelScoreText = '(() => { const label = document.querySelector("#privacy-model-threshold"); return label?.parentElement?.querySelector("span:last-child")?.textContent; })()';
  const pluginThreshold = await evaluate(modelScoreText);
  check('plugin threshold is editable', pluginThreshold !== null && pluginThreshold !== '0.80');
  await action('selectModel("AstrLink Guard")');
  check('the built-in model keeps its own threshold', await evaluate(modelScoreText), '0.80');
  await action('selectModel("Demo Guard")');
  check('plugin threshold survives model switches', await evaluate(modelScoreText), pluginThreshold);
  await action('state.modelCatalog.errors = ["Fixture plugin error"]');
  await click('gateway.privacy.model.refreshCatalog');
  const catalogErrorsLabel = await action('t("gateway.privacy.model.catalogErrors", { errors: "Fixture plugin error" })');
  await waitFor('document.querySelector(".ant-tabs-tabpane-active")?.textContent.includes(' + JSON.stringify(catalogErrorsLabel) + ')');
  check('catalog refresh surfaces plugin errors', await evaluate('document.querySelector(".ant-tabs-tabpane-active").textContent.includes(' + JSON.stringify(catalogErrorsLabel) + ')'));
  check('catalog refresh re-reads the catalog', await action('state.requests.filter(request => request.command === "proxy_gateway_get_privacy_model_catalog").length'), 2);
  await action('state.modelCatalog.errors = []');
  await click('gateway.privacy.model.refreshCatalog');
  await waitFor('!document.querySelector(".ant-tabs-tabpane-active")?.textContent.includes(' + JSON.stringify(catalogErrorsLabel) + ')');
  await action('selectModel("AstrLink Guard")');
  await action('state.failDownload = true');
  await click('gateway.privacy.model.download');
  await waitFor('document.querySelector(".ant-tabs-tabpane-active")?.textContent.includes("Fixture download failed")');
  check('failed model downloads keep the retry action', await evaluate('(() => { const button = [...document.querySelectorAll(".ant-tabs-tabpane-active button")].find(element => element.textContent.trim() === ' + JSON.stringify(downloadLabel) + '); return !!button; })()'));
  await click('gateway.privacy.model.download');
  const readyLabel = await action('t("gateway.privacy.model.status.ready")');
  await waitFor('document.querySelector(".ant-tabs-tabpane-active")?.textContent.includes(' + JSON.stringify(readyLabel) + ')');
  check('downloading refreshes the model state to ready', await evaluate('privacyFixture.state.modelStatus.state === "ready" && privacyFixture.state.modelStatus.downloadedBytes === privacyFixture.state.modelStatus.totalBytes && privacyFixture.state.requests.some(request => request.command === "proxy_gateway_download_privacy_model")'));

  await action('state.settings.enabled = true');
  await click('gateway.privacy.save');
  await waitFor('!document.querySelector(".ant-modal")');
  check('saving the policy preserves a concurrent backend toggle', await action('state.settings.enabled'));
  check('policy submission updates every policy field without the toggle', await evaluate('Object.keys(privacyFixture.state.requests.filter(request => request.command.includes("update")).at(-1).args.update).sort()'), ['actions', 'keep_key_shape', 'model', 'model_scores', 'notify_masked', 'route_to', 'rules', 'words', 'words_any_case', 'words_whole']);
  check('saving persists the enabled local model', await action('state.settings.model.enabled'), true);
  check('saving persists the plugin threshold without touching built-in scores', await evaluate('[privacyFixture.state.settings.model_scores["plugin:demo:guard"], "astrlink-guard" in privacyFixture.state.settings.model_scores]'), [Number(pluginThreshold), false]);
  check('saving persists the key shape preference', await action('state.settings.keep_key_shape'), true);
  check('saving persists a personal builtin toggle', await action('state.settings.rules.builtins.includes("phone")'), true);
  check('saving persists the per-kind action', await action('state.settings.actions.API_KEY'), 'block');
  check('saving persists words and match options', await evaluate('[privacyFixture.state.settings.words, privacyFixture.state.settings.words_any_case, privacyFixture.state.settings.words_whole, privacyFixture.state.settings.notify_masked]'), [['project-codename'], true, true, true]);
  check('saving persists the prefix match type and default category', await evaluate('[privacyFixture.state.settings.rules.custom[0].kind, privacyFixture.state.settings.rules.custom[0].value_kind]'), ['prefix', 'CUSTOM']);
  check('allowed values preserve spaces during the form-save-read round trip', await action('state.settings.rules.allowlist'), ['first', ' second ']);

  await action('state.failSave = true');
  await action('toggle()');
  check('failed toggle keeps the saved preference and shows an error', await evaluate('document.querySelector("[aria-labelledby=gateway-privacy-toggle-label]").getAttribute("aria-checked") === "true" && !!document.querySelector("[role=alert]")'));
  await action('toggle()');
  check('toggle can retry after failure', await action('state.settings.enabled'), false);
  await click('gateway.privacy.manage');
  await click('gateway.privacy.tabs.custom');
  check('reopening the editor loads the saved rule', await evaluate('document.querySelector(".ant-tabs-tabpane-active input[placeholder]").value'), 'Local secret');
  const prefixLabel = await action('t("gateway.privacy.prefix")');
  check('reopening keeps the prefix match type', await evaluate('document.querySelector(".ant-tabs-tabpane-active .ant-select-content")?.textContent.trim()'), prefixLabel);
  await click('gateway.privacy.tabs.actions');
  const blockLabel = await action('t("gateway.privacy.actions.block")');
  check('reopening keeps the configured action', await evaluate('(() => { const row = [...document.querySelectorAll("[data-privacy-kind]")].find(element => element.dataset.privacyKind === "API_KEY"); return row?.querySelector("[role=\\"radio\\"][aria-checked=\\"true\\"]")?.textContent.trim(); })()'), blockLabel);
  await click('gateway.privacy.cancel');

  await open('model=' + encodeURIComponent('plugin:disabled:model'));
  await click('gateway.privacy.manage');
  await click('gateway.privacy.tabs.model');
  const unavailableLabel = await action('t("gateway.privacy.model.selectedUnavailable")');
  await waitFor('document.querySelector(".ant-tabs-tabpane-active")?.textContent.includes(' + JSON.stringify(unavailableLabel) + ')');
  check('a selected plugin missing from the catalog shows an unavailable error', await evaluate('document.querySelector(".ant-tabs-tabpane-active").textContent.includes(' + JSON.stringify(unavailableLabel) + ')'));
  await action('selectModel("AstrLink Guard")');
  await waitFor('!document.querySelector(".ant-tabs-tabpane-active")?.textContent.includes(' + JSON.stringify(unavailableLabel) + ')');
  check('an unavailable selection can be switched back to the built-in model', await evaluate('document.querySelector(".ant-tabs-tabpane-active").textContent.includes(' + JSON.stringify(modelNameLabel) + ')'));
  await click('gateway.privacy.cancel');

  for (const mode of ['light', 'dark', 'system']) {
    await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'dark' }] });
    await open('theme=' + mode + '&language=' + (mode === 'light' ? 'zh-CN' : 'en-US'));
    await screenshotSettings('settings-' + mode);
    await click('gateway.privacy.manage');
    await click('gateway.privacy.tabs.custom');
    await click('gateway.privacy.addRule');
    await action('selectRegex()');
    await input('.ant-tabs-tabpane-active input[placeholder]', 'LongRuleName'.repeat(16));
    await input('.ant-tabs-tabpane-active textarea', 'LongSecretValue'.repeat(40));
    await settleAnimations();
    check(mode + ' theme shows the full regular-expression option', await selectedOptionFits());
    check(mode + ' theme separates the action row from the footer explanation', await evaluate('(() => { const button = [...document.querySelectorAll(".ant-tabs-tabpane-active button")].at(-1); const hint = document.querySelector(".ant-modal-body > p:last-child"); return hint.getBoundingClientRect().top - button.getBoundingClientRect().bottom >= 12; })()'));
    const { data } = await send('Page.captureScreenshot', { format: 'png' });
    await writeFile(path.join(artifactRoot, mode + '.png'), Buffer.from(data, 'base64'));
    check(mode + ' theme keeps long form values inside the viewport', await evaluate('document.documentElement.scrollWidth <= innerWidth && document.querySelector(".ant-modal").scrollWidth <= document.querySelector(".ant-modal").clientWidth'));
  }
  await send('Emulation.setDeviceMetricsOverride', { width: 600, height: 850, deviceScaleFactor: 1, mobile: false });
  await delay(200);
  check('narrow viewport shows the full regular-expression option', await selectedOptionFits());
  check('narrow viewport does not overflow', await evaluate('document.documentElement.scrollWidth <= innerWidth && document.querySelector(".ant-modal").scrollWidth <= document.querySelector(".ant-modal").clientWidth && document.querySelector(".ant-modal-wrap").scrollWidth <= document.querySelector(".ant-modal-wrap").clientWidth'));
  const { data } = await send('Page.captureScreenshot', { format: 'png' });
  await writeFile(path.join(artifactRoot, 'narrow.png'), Buffer.from(data, 'base64'));
  return checks;
}
