#!/usr/bin/env node
/**
 * Generate the DSH provider catalog and bundled model projections from an
 * installed @earendil-works/pi-ai package.
 *
 * The app does not depend on pi-ai at runtime, so the provider metadata and
 * the bundled default models are compile-time resources. This script reads
 * only JSON files from the package (it never imports or executes package
 * code) and writes:
 *
 *   - tauri/resources/dsh_provider_catalog.json
 *   - tauri/resources/dsh_builtin_models.json (adds/updates `google`)
 *
 * Usage:
 *   node scripts/generate-dsh-provider-resources.mjs --pi-ai-dir=<path>
 *
 * `<path>` is the package root containing `dist/providers/data/*.json`.
 */

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const resourcesDir = path.join(repoRoot, 'tauri', 'resources');

/**
 * The routes `DSH_BUILTIN_PROVIDERS` in tauri/src/coding/dsh/constants.rs
 * serves. Keep this list in the same order as the Rust constant.
 */
const PROVIDER_KEYS = [
  'amazon-bedrock',
  'ant-ling',
  'anthropic',
  'azure',
  'baseten',
  'cerebras',
  'cloudflare-ai-gateway',
  'cloudflare-workers-ai',
  'deepseek',
  'fireworks',
  'github-copilot',
  'google',
  'google-vertex',
  'groq',
  'huggingface',
  'kimi-coding',
  'meta',
  'minimax',
  'minimax-cn',
  'mistral',
  'moonshotai',
  'moonshotai-cn',
  'nvidia',
  'openai',
  'openai-codex',
  'opencode',
  'opencode-go',
  'openrouter',
  'qwen-token-plan',
  'qwen-token-plan-cn',
  'qwen-token-plan-individual',
  'radius',
  'together',
  'vercel-ai-gateway',
  'xai',
  'xiaomi',
  'xiaomi-token-plan-ams',
  'xiaomi-token-plan-cn',
  'xiaomi-token-plan-sgp',
  'zai',
  'zai-coding-cn',
];

/**
 * Authentication facts that cannot be derived from the model catalog.
 * `api-key` routes accept the credential this app writes; `extra-env` routes
 * accept it too but need provider-specific environment/project values;
 * `oauth-only` routes have no api-key method at all.
 */
const AUTH_OVERRIDES = {
  'openai-codex': 'oauth-only',
  'google-vertex': 'extra-env',
  'amazon-bedrock': 'extra-env',
  'cloudflare-ai-gateway': 'extra-env',
  'cloudflare-workers-ai': 'extra-env',
};

/** Prefer protocols whose model-list endpoint the shared fetch tool understands. */
const API_PRIORITY = [
  'openai-completions',
  'openai-responses',
  'anthropic-messages',
  'google-generative-ai',
  'google-vertex',
];

function readJson(filePath) {
  return JSON.parse(fs.readFileSync(filePath, 'utf8'));
}

function parseArgs(argv) {
  const arg = argv.find((item) => item.startsWith('--pi-ai-dir='));
  if (!arg) {
    throw new Error('Missing --pi-ai-dir=<path to the pi-ai package root>');
  }
  return { piAiDir: arg.slice('--pi-ai-dir='.length) };
}

function chatModelsForApi(data, api) {
  const models = data[api];
  if (!models || typeof models !== 'object') {
    return [];
  }
  return Object.values(models).filter((model) => (
    model && typeof model === 'object' && model.type === 'chat'
  ));
}

function firstNonEmptyBaseUrl(models) {
  for (const model of models) {
    if (typeof model.baseUrl === 'string' && model.baseUrl.trim()) {
      return model.baseUrl.trim();
    }
  }
  return '';
}

/** Pick the metadata protocol/base URL used for display and model discovery. */
function pickDefaultEndpoint(data) {
  const apis = Object.keys(data);
  const ordered = [
    ...API_PRIORITY.filter((api) => apis.includes(api)),
    ...apis.filter((api) => !API_PRIORITY.includes(api)),
  ];
  for (const api of ordered) {
    const models = chatModelsForApi(data, api);
    if (models.length === 0) {
      continue;
    }
    const baseUrl = firstNonEmptyBaseUrl(models);
    if (baseUrl) {
      return { api, baseUrl };
    }
  }
  // A route can exist without a usable default endpoint (e.g. Azure needs the
  // deployment resource). Keep its first chat API so the card still names it.
  for (const api of ordered) {
    const models = chatModelsForApi(data, api);
    if (models.length > 0) {
      return { api, baseUrl: '' };
    }
  }
  return undefined;
}

function thinkingLevelMapToEfforts(thinkingLevelMap) {
  if (!thinkingLevelMap || typeof thinkingLevelMap !== 'object') {
    return undefined;
  }
  const efforts = {};
  for (const [level, value] of Object.entries(thinkingLevelMap)) {
    if (typeof value === 'string' && value.trim()) {
      efforts[level] = value;
    }
  }
  return Object.keys(efforts).length > 0 ? efforts : undefined;
}

/** Project one pi-ai catalog model into the dsh route model profile shape. */
function projectModel(model) {
  const projected = {
    id: model.id,
    name: model.name,
    api: model.api,
    baseURL: model.baseUrl,
  };
  if (typeof model.contextWindow === 'number') {
    projected.contextWindow = model.contextWindow;
  }
  if (typeof model.maxTokens === 'number') {
    projected.maxTokens = model.maxTokens;
  }
  if (typeof model.reasoning === 'boolean') {
    projected.reasoning = model.reasoning;
  }
  if (Array.isArray(model.input) && model.input.length > 0) {
    projected.input = model.input;
  }
  const reasoningEfforts = thinkingLevelMapToEfforts(model.thinkingLevelMap);
  if (reasoningEfforts) {
    projected.reasoningEfforts = reasoningEfforts;
  }
  if (model.compat && typeof model.compat === 'object' && Object.keys(model.compat).length > 0) {
    projected.compat = model.compat;
  }
  return projected;
}

function buildProviderCatalog(piAiDir) {
  const dataDir = path.join(piAiDir, 'dist', 'providers', 'data');
  const catalog = {};
  for (const key of PROVIDER_KEYS) {
    const filePath = path.join(dataDir, `${key}.json`);
    if (!fs.existsSync(filePath)) {
      throw new Error(`Missing pi-ai provider data for "${key}": ${filePath}`);
    }
    const data = readJson(filePath);
    const endpoint = pickDefaultEndpoint(data);
    if (!endpoint) {
      throw new Error(`No chat models in pi-ai provider data for "${key}"`);
    }
    catalog[key] = {
      api: endpoint.api,
      baseUrl: endpoint.baseUrl,
      auth: AUTH_OVERRIDES[key] ?? 'api-key',
    };
  }
  return catalog;
}

function buildGoogleModels(piAiDir) {
  const filePath = path.join(piAiDir, 'dist', 'providers', 'data', 'google.json');
  const data = readJson(filePath);
  return chatModelsForApi(data, 'google-generative-ai').map(projectModel);
}

function writeJson(filePath, value) {
  fs.writeFileSync(filePath, `${JSON.stringify(value, null, 2)}\n`, 'utf8');
}

function main() {
  const { piAiDir } = parseArgs(process.argv.slice(2));
  const catalog = buildProviderCatalog(piAiDir);
  writeJson(path.join(resourcesDir, 'dsh_provider_catalog.json'), catalog);

  const modelsPath = path.join(resourcesDir, 'dsh_builtin_models.json');
  const bundledModels = readJson(modelsPath);
  bundledModels.google = buildGoogleModels(piAiDir);
  writeJson(modelsPath, bundledModels);

  console.log(`Wrote ${Object.keys(catalog).length} provider routes.`);
  console.log(`Wrote ${bundledModels.google.length} Google chat models.`);
}

main();
