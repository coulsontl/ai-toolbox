/**
 * Curated non-chat preset models for the model router and custom channels.
 *
 * Kept separate from `PRESET_MODELS` (`tauri/resources/preset_models.json`),
 * which feeds Coding CLI synchronization and its pricing assertions. These
 * entries describe embedding, rerank, image, video, audio and decision models
 * that the model router offers as pick-list presets and that custom channels
 * offer per protocol.
 *
 * The compile-time defaults mirror `tauri/resources/non_chat_preset_models.json`
 * and can be replaced in place by the cached / remotely refreshed payload.
 *
 * Pure data and types only: no React, Tauri, JSON or runtime `@/` imports, so
 * Node can load this module directly in unit tests.
 */

import type { PresetModel } from '@/constants/presetModels';
import type { CustomChannelProtocol, ModelRouteModelType } from '@/services';
import type { ModelRouteDeveloper } from './modelRouteHelpers';

/** Model route kinds covered by the non-chat preset catalog. */
export type NonChatModelRouteModelType = Exclude<ModelRouteModelType, 'chat'>;

export interface NonChatPresetModel extends PresetModel {
  developer: ModelRouteDeveloper;
  modelType: NonChatModelRouteModelType;
  protocols: readonly CustomChannelProtocol[];
  modalities: { input: string[]; output: string[] };
  /**
   * Additional route model types this preset can serve. `decider` answers both
   * the System One and the OpenAI Decisions route types, so filtering the
   * router editor by `decisions` still offers a real model ID.
   */
  compatibleModelTypes?: readonly NonChatModelRouteModelType[];
  contextLimit?: number;
  outputLimit?: number;
  vision?: boolean;
  temperature?: boolean;
}

const OPENAI_EMBEDDINGS: readonly CustomChannelProtocol[] = ['openai-embeddings'];
const JINA_EMBEDDINGS: readonly CustomChannelProtocol[] = ['jina-embeddings', 'openai-embeddings'];
const GEMINI_EMBEDDINGS: readonly CustomChannelProtocol[] = [
  'gemini-embeddings',
  'openai-embeddings',
];

const OPENAI_VIDEO: readonly CustomChannelProtocol[] = ['openai-video'];
const SEEDANCE_VIDEO: readonly CustomChannelProtocol[] = ['seedance-video', 'openai-video'];

const AUDIO_SPEECH: readonly CustomChannelProtocol[] = ['openai-audio-speech'];
const AUDIO_TRANSCRIPTIONS: readonly CustomChannelProtocol[] = ['openai-audio-transcriptions'];
const AUDIO_TRANSCRIPTIONS_TRANSLATIONS: readonly CustomChannelProtocol[] = [
  'openai-audio-transcriptions',
  'openai-audio-translations',
];
const AUDIO_ALL: readonly CustomChannelProtocol[] = [
  'openai-audio-speech',
  'openai-audio-transcriptions',
  'openai-audio-translations',
];

interface ModalityOptions {
  input?: string[];
  output?: string[];
  contextLimit?: number;
  outputLimit?: number;
  vision?: boolean;
  temperature?: boolean;
}

const optionalFields = (options: ModalityOptions) => ({
  ...(options.contextLimit !== undefined ? { contextLimit: options.contextLimit } : {}),
  ...(options.outputLimit !== undefined ? { outputLimit: options.outputLimit } : {}),
  ...(options.vision !== undefined ? { vision: options.vision } : {}),
  ...(options.temperature !== undefined ? { temperature: options.temperature } : {}),
});

function embeddingModel(
  id: string,
  name: string,
  developer: ModelRouteDeveloper,
  protocols: readonly CustomChannelProtocol[],
  options: Pick<ModalityOptions, 'input' | 'contextLimit' | 'vision'> = {},
): NonChatPresetModel {
  const input = options.input ?? ['text'];
  return {
    id,
    name,
    developer,
    modelType: 'embedding',
    protocols,
    modalities: { input, output: ['text'] },
    ...optionalFields({
      ...options,
      temperature: false,
    }),
  };
}

function rerankModel(
  id: string,
  name: string,
  developer: ModelRouteDeveloper,
  options: Pick<ModalityOptions, 'input' | 'contextLimit' | 'vision'> = {},
): NonChatPresetModel {
  return {
    id,
    name,
    developer,
    modelType: 'rerank',
    protocols: ['jina-rerank'],
    modalities: { input: options.input ?? ['text'], output: ['text'] },
    ...optionalFields({
      ...options,
      temperature: false,
    }),
  };
}

interface ImageModelOptions extends Pick<ModalityOptions, 'input' | 'contextLimit' | 'outputLimit' | 'vision' | 'temperature'> {
  /** Whether the model accepts `/images/edits` image input. */
  edit?: boolean;
}

function imageModel(
  id: string,
  name: string,
  developer: ModelRouteDeveloper,
  options: ImageModelOptions = {},
): NonChatPresetModel {
  const edit = options.edit === true;
  const protocols: readonly CustomChannelProtocol[] = edit
    ? ['openai-image-generation', 'openai-image-edit']
    : ['openai-image-generation'];
  return {
    id,
    name,
    developer,
    modelType: 'image',
    protocols,
    modalities: {
      input: options.input ?? (edit ? ['text', 'image'] : ['text']),
      output: ['image'],
    },
    ...optionalFields({
      ...options,
      vision: options.vision ?? (edit ? true : undefined),
      temperature: options.temperature ?? false,
    }),
  };
}

interface VideoModelOptions extends Pick<ModalityOptions, 'input' | 'contextLimit' | 'outputLimit' | 'vision' | 'temperature'> {
  protocols?: readonly CustomChannelProtocol[];
}

function videoModel(
  id: string,
  name: string,
  developer: ModelRouteDeveloper,
  options: VideoModelOptions = {},
): NonChatPresetModel {
  const input = options.input ?? ['text'];
  return {
    id,
    name,
    developer,
    modelType: 'video',
    protocols: options.protocols ?? OPENAI_VIDEO,
    modalities: { input, output: ['video'] },
    ...optionalFields({
      ...options,
      vision: options.vision ?? input.includes('image'),
      temperature: options.temperature ?? false,
    }),
  };
}

interface AudioModelOptions extends Pick<ModalityOptions, 'input' | 'output' | 'contextLimit' | 'outputLimit' | 'vision' | 'temperature'> {
  protocols: readonly CustomChannelProtocol[];
}

function audioModel(
  id: string,
  name: string,
  developer: ModelRouteDeveloper,
  options: AudioModelOptions,
): NonChatPresetModel {
  const input = options.input ?? ['text'];
  const output = options.output ?? ['audio'];
  return {
    id,
    name,
    developer,
    modelType: 'audio',
    protocols: options.protocols,
    modalities: { input, output },
    ...optionalFields({
      ...options,
      vision: options.vision ?? input.includes('image'),
      temperature: options.temperature ?? false,
    }),
  };
}

const EMBEDDING_MODELS: readonly NonChatPresetModel[] = [
  // OpenAI
  embeddingModel('text-embedding-3-large', 'Text Embedding 3 Large', 'openai', OPENAI_EMBEDDINGS, {
    contextLimit: 8191,
  }),
  embeddingModel('text-embedding-3-small', 'Text Embedding 3 Small', 'openai', OPENAI_EMBEDDINGS, {
    contextLimit: 8191,
  }),
  embeddingModel('text-embedding-ada-002', 'Text Embedding Ada 002', 'openai', OPENAI_EMBEDDINGS, {
    contextLimit: 8192,
  }),
  // Google
  embeddingModel('gemini-embedding-2', 'Gemini Embedding 2', 'google', GEMINI_EMBEDDINGS, {
    input: ['text', 'image', 'audio', 'video', 'pdf'],
    contextLimit: 8192,
    vision: true,
  }),
  embeddingModel('gemini-embedding-001', 'Gemini Embedding 001', 'google', GEMINI_EMBEDDINGS, {
    contextLimit: 2048,
  }),
  embeddingModel('text-embedding-004', 'Text Embedding 004', 'google', GEMINI_EMBEDDINGS, {
    contextLimit: 2048,
  }),
  // Jina
  embeddingModel('jina-embeddings-v4', 'Jina Embeddings v4', 'jina', JINA_EMBEDDINGS, {
    input: ['text', 'image'],
    contextLimit: 32768,
    vision: true,
  }),
  embeddingModel('jina-embeddings-v3', 'Jina Embeddings v3', 'jina', JINA_EMBEDDINGS, {
    contextLimit: 8192,
  }),
  embeddingModel('jina-clip-v2', 'Jina CLIP v2', 'jina', JINA_EMBEDDINGS, {
    input: ['text', 'image'],
    contextLimit: 8192,
    vision: true,
  }),
  embeddingModel(
    'jina-embeddings-v2-base-en',
    'Jina Embeddings v2 Base EN',
    'jina',
    JINA_EMBEDDINGS,
    { contextLimit: 8192 },
  ),
  embeddingModel(
    'jina-embeddings-v2-base-zh',
    'Jina Embeddings v2 Base ZH',
    'jina',
    JINA_EMBEDDINGS,
    { contextLimit: 8192 },
  ),
  // ByteDance
  embeddingModel(
    'doubao-embedding-vision-251215',
    'Doubao Embedding Vision 251215',
    'bytedance',
    OPENAI_EMBEDDINGS,
    { input: ['image', 'text', 'video'], contextLimit: 128000, vision: true },
  ),
  embeddingModel(
    'doubao-embedding-vision-250615',
    'Doubao Embedding Vision 250615',
    'bytedance',
    OPENAI_EMBEDDINGS,
    { input: ['image', 'text', 'video'], contextLimit: 128000, vision: true },
  ),
  embeddingModel(
    'doubao-embedding-large-text-250515',
    'Doubao Embedding Large Text 250515',
    'bytedance',
    OPENAI_EMBEDDINGS,
    { contextLimit: 4096 },
  ),
  embeddingModel(
    'doubao-embedding-text-240715',
    'Doubao Embedding Text 240715',
    'bytedance',
    OPENAI_EMBEDDINGS,
    { contextLimit: 512 },
  ),
  // Qwen
  embeddingModel('text-embedding-v4', 'Text Embedding V4', 'qwen', OPENAI_EMBEDDINGS, {
    contextLimit: 8192,
  }),
  embeddingModel('text-embedding-v3', 'Text Embedding V3', 'qwen', OPENAI_EMBEDDINGS, {
    contextLimit: 8192,
  }),
  embeddingModel('qwen3-embedding-8b', 'Qwen3 Embedding 8B', 'qwen', OPENAI_EMBEDDINGS, {
    contextLimit: 32768,
  }),
  embeddingModel('qwen3-embedding-4b', 'Qwen3 Embedding 4B', 'qwen', OPENAI_EMBEDDINGS, {
    contextLimit: 32768,
  }),
  embeddingModel('qwen3-embedding-0.6b', 'Qwen3 Embedding 0.6B', 'qwen', OPENAI_EMBEDDINGS, {
    contextLimit: 32768,
  }),
  // Cohere
  embeddingModel('embed-v4.0', 'Embed v4.0', 'cohere', OPENAI_EMBEDDINGS, {
    input: ['text', 'image'],
    contextLimit: 128000,
    vision: true,
  }),
  embeddingModel(
    'embed-multilingual-v3.0',
    'Embed Multilingual v3.0',
    'cohere',
    OPENAI_EMBEDDINGS,
    { contextLimit: 512 },
  ),
  embeddingModel('embed-english-v3.0', 'Embed English v3.0', 'cohere', OPENAI_EMBEDDINGS, {
    contextLimit: 512,
  }),
  // Voyage
  embeddingModel('voyage-3.5', 'Voyage 3.5', 'voyage', OPENAI_EMBEDDINGS, {
    contextLimit: 32000,
  }),
  embeddingModel('voyage-3.5-lite', 'Voyage 3.5 Lite', 'voyage', OPENAI_EMBEDDINGS, {
    contextLimit: 32000,
  }),
  embeddingModel('voyage-3-large', 'Voyage 3 Large', 'voyage', OPENAI_EMBEDDINGS, {
    contextLimit: 32000,
  }),
  embeddingModel('voyage-code-3', 'Voyage Code 3', 'voyage', OPENAI_EMBEDDINGS, {
    contextLimit: 32000,
  }),
  embeddingModel('voyage-multimodal-3', 'Voyage Multimodal 3', 'voyage', OPENAI_EMBEDDINGS, {
    input: ['text', 'image'],
    contextLimit: 32000,
    vision: true,
  }),
  // Mistral
  embeddingModel('mistral-embed', 'Mistral Embed', 'mistral', OPENAI_EMBEDDINGS, {
    contextLimit: 8000,
  }),
  embeddingModel('codestral-embed', 'Codestral Embed', 'mistral', OPENAI_EMBEDDINGS, {
    contextLimit: 8192,
  }),
  // Zhipu
  embeddingModel('embedding-3', 'Embedding-3', 'zhipu', OPENAI_EMBEDDINGS, {
    contextLimit: 8192,
  }),
  embeddingModel('embedding-2', 'Embedding-2', 'zhipu', OPENAI_EMBEDDINGS, {
    contextLimit: 8192,
  }),
  // Nvidia
  embeddingModel(
    'nvidia/llama-nemotron-embed-vl-1b-v2',
    'Llama Nemotron Embed VL 1B v2',
    'nvidia',
    OPENAI_EMBEDDINGS,
    { input: ['text', 'image'], contextLimit: 8192, vision: true },
  ),
  embeddingModel(
    'nvidia/llama-embed-nemotron-8b',
    'Llama Embed Nemotron 8B',
    'nvidia',
    OPENAI_EMBEDDINGS,
    { contextLimit: 32768 },
  ),
  // BAAI
  embeddingModel('BAAI/bge-m3', 'BGE-M3', 'other', OPENAI_EMBEDDINGS, {
    contextLimit: 8192,
  }),
  embeddingModel('bge-m3', 'bge-m3', 'other', OPENAI_EMBEDDINGS, {
    contextLimit: 8192,
  }),
  embeddingModel('BAAI/bge-large-zh-v1.5', 'BGE Large ZH v1.5', 'other', OPENAI_EMBEDDINGS, {
    contextLimit: 512,
  }),
  embeddingModel('BAAI/bge-large-en-v1.5', 'BGE Large EN v1.5', 'other', OPENAI_EMBEDDINGS, {
    contextLimit: 512,
  }),
];

const RERANK_MODELS: readonly NonChatPresetModel[] = [
  // Jina
  rerankModel('jina-reranker-v3', 'Jina Reranker v3', 'jina'),
  rerankModel(
    'jina-reranker-v2-base-multilingual',
    'Jina Reranker v2 Base Multilingual',
    'jina',
  ),
  rerankModel('jina-reranker-m0', 'Jina Reranker m0', 'jina', {
    input: ['text', 'image'],
    vision: true,
  }),
  rerankModel('jina-colbert-v2', 'Jina ColBERT v2', 'jina'),
  // Cohere
  rerankModel('rerank-v3.5', 'Rerank v3.5', 'cohere', { contextLimit: 4096 }),
  rerankModel('rerank-multilingual-v3.0', 'Rerank Multilingual v3.0', 'cohere', {
    contextLimit: 4096,
  }),
  rerankModel('rerank-english-v3.0', 'Rerank English v3.0', 'cohere', {
    contextLimit: 4096,
  }),
  // Qwen
  rerankModel('qwen3-reranker-8b', 'Qwen3 Reranker 8B', 'qwen', { contextLimit: 32768 }),
  rerankModel('qwen3-reranker-4b', 'Qwen3 Reranker 4B', 'qwen', { contextLimit: 32768 }),
  rerankModel('qwen3-reranker-0.6b', 'Qwen3 Reranker 0.6B', 'qwen', { contextLimit: 32768 }),
  rerankModel('gte-rerank-v2', 'GTE Rerank v2', 'qwen', { contextLimit: 8192 }),
  // Voyage
  rerankModel('rerank-2.5', 'Rerank 2.5', 'voyage'),
  rerankModel('rerank-2.5-lite', 'Rerank 2.5 Lite', 'voyage'),
  rerankModel('rerank-2', 'Rerank 2', 'voyage'),
  // Nvidia
  rerankModel(
    'nvidia/llama-nemotron-rerank-vl-1b-v2',
    'Llama Nemotron Rerank VL 1B v2',
    'nvidia',
    { input: ['text', 'image'], contextLimit: 10240, vision: true },
  ),
  rerankModel('nvidia/rerank-qa-mistral-4b', 'Rerank QA Mistral 4B', 'nvidia', {
    contextLimit: 128000,
  }),
  // BAAI
  rerankModel('BAAI/bge-reranker-v2-m3', 'BGE Reranker v2 M3', 'other', {
    contextLimit: 8192,
  }),
  rerankModel('bge-reranker-v2-m3', 'bge-reranker-v2-m3', 'other', {
    contextLimit: 8192,
  }),
  rerankModel('bge-reranker-large', 'bge-reranker-large', 'other', {
    contextLimit: 512,
  }),
];

const IMAGE_MODELS: readonly NonChatPresetModel[] = [
  // OpenAI
  imageModel('gpt-image-2', 'GPT Image 2', 'openai', { edit: true, contextLimit: 8192 }),
  imageModel('gpt-image-1.5', 'GPT Image 1.5', 'openai', { edit: true, contextLimit: 8192 }),
  imageModel('gpt-image-1', 'GPT Image 1', 'openai', { edit: true, contextLimit: 8192 }),
  imageModel('gpt-image-1-mini', 'GPT Image 1 Mini', 'openai', { edit: true, contextLimit: 8192 }),
  imageModel('chatgpt-image-latest', 'ChatGPT Image Latest', 'openai', {
    edit: true,
    contextLimit: 8192,
  }),
  imageModel('gpt-4o-image', 'GPT-4o Image', 'openai', { edit: true, contextLimit: 8192 }),
  imageModel('dall-e-3', 'DALL-E 3', 'openai', { contextLimit: 8192 }),
  imageModel('dall-e-2', 'DALL-E 2', 'openai', { edit: true, contextLimit: 8192 }),
  // Google
  imageModel('gemini-3.1-flash-image', 'Gemini 3.1 Flash Image', 'google', {
    edit: true,
    input: ['text', 'image', 'video', 'pdf'],
    contextLimit: 131072,
    outputLimit: 32768,
    temperature: true,
  }),
  imageModel('gemini-3.1-flash-lite-image', 'Gemini 3.1 Flash Lite Image', 'google', {
    edit: true,
    input: ['text', 'image'],
    contextLimit: 65536,
    outputLimit: 4096,
    temperature: true,
  }),
  imageModel('gemini-3-pro-image', 'Gemini 3 Pro Image', 'google', {
    edit: true,
    input: ['text', 'image'],
    contextLimit: 65536,
    outputLimit: 32768,
    temperature: true,
  }),
  imageModel('gemini-3-pro-image-preview', 'Gemini 3 Pro Image Preview', 'google', {
    edit: true,
    input: ['text', 'image'],
    contextLimit: 8192,
    outputLimit: 8192,
  }),
  imageModel('gemini-2.5-flash-image', 'Gemini 2.5 Flash Image', 'google', {
    edit: true,
    input: ['text', 'image'],
    contextLimit: 32768,
    outputLimit: 32768,
    temperature: true,
  }),
  imageModel('gemini-2.5-flash-image-preview', 'Gemini 2.5 Flash Image Preview', 'google', {
    edit: true,
    input: ['text', 'image'],
    contextLimit: 32768,
    outputLimit: 32768,
  }),
  imageModel('imagen-4.0-ultra-generate-001', 'Imagen 4.0 Ultra Generate 001', 'google', {
    contextLimit: 8192,
  }),
  imageModel('imagen-4.0-generate-001', 'Imagen 4.0 Generate 001', 'google', {
    contextLimit: 8192,
  }),
  imageModel('imagen-4.0-fast-generate-001', 'Imagen 4.0 Fast Generate 001', 'google', {
    contextLimit: 8192,
  }),
  imageModel('imagen-4.0', 'Imagen 4.0', 'google', { contextLimit: 8192 }),
  imageModel('imagen-3.0-generate-002', 'Imagen 3.0 Generate 002', 'google', {
    contextLimit: 8192,
  }),
  // ByteDance
  imageModel('doubao-seedream-5-0-pro-260628', 'Doubao Seedream 5.0 Pro', 'bytedance', {
    edit: true,
  }),
  imageModel('doubao-seedream-5-0-flash-260915', 'Doubao Seedream 5.0 Flash', 'bytedance', {
    edit: true,
  }),
  imageModel('doubao-seedream-5-0-260128', 'Doubao Seedream 5.0', 'bytedance', {
    edit: true,
  }),
  imageModel('doubao-seedream-4-5-251128', 'Doubao Seedream 4.5 251128', 'bytedance', {
    edit: true,
  }),
  imageModel('doubao-seedream-4-5', 'Doubao Seedream 4.5', 'bytedance', {
    edit: true,
    contextLimit: 8192,
  }),
  imageModel('doubao-seedream-4-0-250828', 'Doubao Seedream 4.0 250828', 'bytedance', {
    edit: true,
  }),
  imageModel('doubao-seedream-4-0', 'Doubao Seedream 4.0', 'bytedance', {
    edit: true,
    contextLimit: 8192,
  }),
  // Qwen
  imageModel('qwen-image-plus', 'Qwen Image Plus', 'qwen', { contextLimit: 8192 }),
  imageModel('qwen-image', 'Qwen Image', 'qwen', { contextLimit: 8192 }),
  imageModel('qwen-image-edit', 'Qwen Image Edit', 'qwen', {
    edit: true,
    contextLimit: 8192,
  }),
  imageModel('wanx2.1-t2i-plus', 'Wanx 2.1 T2I Plus', 'qwen'),
  imageModel('wanx2.1-t2i-turbo', 'Wanx 2.1 T2I Turbo', 'qwen'),
  // xAI
  imageModel('grok-imagine-image', 'Grok Imagine Image', 'xai', {
    edit: true,
    contextLimit: 16000,
  }),
  // Zhipu
  imageModel('cogview-4', 'CogView-4', 'zhipu'),
  imageModel('cogview-3-plus', 'CogView-3 Plus', 'zhipu'),
  // Black Forest Labs
  imageModel('flux-2-max', 'FLUX.2 Max', 'bfl', { edit: true }),
  imageModel('flux-2-pro', 'FLUX.2 Pro', 'bfl', { edit: true }),
  imageModel('flux-2-flex', 'FLUX.2 Flex', 'bfl', { edit: true }),
  imageModel('flux-kontext-max', 'FLUX Kontext Max', 'bfl', { edit: true }),
  imageModel('flux-kontext-pro', 'FLUX Kontext Pro', 'bfl', { edit: true }),
  imageModel('flux-1.1-pro', 'FLUX 1.1 Pro', 'bfl'),
];

const VIDEO_MODELS: readonly NonChatPresetModel[] = [
  // OpenAI
  videoModel('sora-2-pro', 'Sora 2 Pro', 'openai', { input: ['text', 'image'] }),
  videoModel('sora-2', 'Sora 2', 'openai', { input: ['text', 'image'] }),
  // ByteDance
  videoModel('doubao-seedance-2-5-260628', 'Doubao Seedance 2.5', 'bytedance', {
    protocols: SEEDANCE_VIDEO,
    input: ['text', 'image', 'video'],
  }),
  videoModel('doubao-seedance-2-0-260128', 'Doubao Seedance 2.0', 'bytedance', {
    protocols: SEEDANCE_VIDEO,
    input: ['text', 'image', 'video'],
  }),
  videoModel('doubao-seedance-2-0-fast-260128', 'Doubao Seedance 2.0 Fast', 'bytedance', {
    protocols: SEEDANCE_VIDEO,
    input: ['text', 'image', 'video'],
  }),
  videoModel('doubao-seedance-2-0-mini-260615', 'Doubao Seedance 2.0 Mini', 'bytedance', {
    protocols: SEEDANCE_VIDEO,
    input: ['text', 'image', 'video'],
  }),
  videoModel('doubao-seedance-1-0-pro-250528', 'Doubao Seedance 1.0 Pro', 'bytedance', {
    protocols: SEEDANCE_VIDEO,
    input: ['text', 'image'],
  }),
  videoModel(
    'doubao-seedance-1-0-pro-fast-251015',
    'Doubao Seedance 1.0 Pro Fast',
    'bytedance',
    {
      protocols: SEEDANCE_VIDEO,
      input: ['text', 'image'],
    },
  ),
  // Google
  videoModel('veo-3.1', 'Veo 3.1', 'google', { input: ['text', 'image'] }),
  videoModel('veo-3.1-fast', 'Veo 3.1 Fast', 'google', { input: ['text', 'image'] }),
  videoModel('veo-3', 'Veo 3', 'google', { input: ['text', 'image'] }),
  videoModel('veo-3-fast', 'Veo 3 Fast', 'google', { input: ['text', 'image'] }),
  videoModel('veo-2', 'Veo 2', 'google', { input: ['text', 'image'] }),
  // xAI
  videoModel('grok-imagine-video-1.5', 'Grok Imagine Video 1.5', 'xai', {
    input: ['text', 'image', 'audio'],
  }),
  videoModel('grok-imagine-video-1.5-lite', 'Grok Imagine Video 1.5 Lite', 'xai', {
    input: ['text', 'image'],
  }),
  videoModel('grok-imagine-video', 'Grok Imagine Video', 'xai', {
    input: ['text', 'image', 'video'],
  }),
  // Qwen
  videoModel('wan2.2-t2v-plus', 'Wan 2.2 T2V Plus', 'qwen'),
  videoModel('wan2.1-t2v-turbo', 'Wan 2.1 T2V Turbo', 'qwen'),
  videoModel('wan2.1-i2v-turbo', 'Wan 2.1 I2V Turbo', 'qwen', { input: ['text', 'image'] }),
  // Zhipu
  videoModel('cogvideox-3', 'CogVideoX-3', 'zhipu', { input: ['text', 'image'] }),
  videoModel('cogvideox-2', 'CogVideoX-2', 'zhipu', { input: ['text', 'image'] }),
  // MiniMax
  videoModel('MiniMax-Hailuo-02', 'MiniMax Hailuo 02', 'minimax', { input: ['text', 'image'] }),
  videoModel('video-01', 'Video-01', 'minimax', { input: ['text', 'image'] }),
  // Nvidia
  videoModel('nvidia/cosmos-transfer2_5-2b', 'Cosmos Transfer 2.5 2B', 'nvidia', {
    input: ['text', 'image', 'video'],
  }),
];

const AUDIO_MODELS: readonly NonChatPresetModel[] = [
  // OpenAI
  audioModel('gpt-4o-mini-tts', 'GPT-4o Mini TTS', 'openai', { protocols: AUDIO_SPEECH }),
  audioModel('tts-1-hd', 'TTS-1 HD', 'openai', { protocols: AUDIO_SPEECH }),
  audioModel('tts-1', 'TTS-1', 'openai', { protocols: AUDIO_SPEECH }),
  audioModel('gpt-4o-transcribe', 'GPT-4o Transcribe', 'openai', {
    protocols: AUDIO_TRANSCRIPTIONS,
    input: ['audio'],
    output: ['text'],
  }),
  audioModel('gpt-4o-mini-transcribe', 'GPT-4o Mini Transcribe', 'openai', {
    protocols: AUDIO_TRANSCRIPTIONS,
    input: ['audio'],
    output: ['text'],
  }),
  audioModel('whisper-1', 'Whisper-1', 'openai', {
    protocols: AUDIO_TRANSCRIPTIONS_TRANSLATIONS,
    input: ['audio'],
    output: ['text'],
  }),
  audioModel('gpt-realtime-2.1', 'GPT-Realtime-2.1', 'openai', {
    protocols: AUDIO_ALL,
    input: ['text', 'audio', 'image'],
    output: ['text', 'audio'],
    contextLimit: 128000,
    outputLimit: 32000,
  }),
  // Google
  audioModel('gemini-3.1-flash-tts-preview', 'Gemini 3.1 Flash TTS Preview', 'google', {
    protocols: AUDIO_SPEECH,
    contextLimit: 8192,
    temperature: true,
  }),
  audioModel('gemini-2.5-pro-preview-tts', 'Gemini 2.5 Pro Preview TTS', 'google', {
    protocols: AUDIO_SPEECH,
    contextLimit: 8192,
    temperature: true,
  }),
  audioModel('gemini-2.5-flash-preview-tts', 'Gemini 2.5 Flash Preview TTS', 'google', {
    protocols: AUDIO_SPEECH,
    contextLimit: 8192,
  }),
  audioModel('gemini-3.5-live-translate-preview', 'Gemini 3.5 Live Translate Preview', 'google', {
    protocols: AUDIO_ALL,
    input: ['audio'],
    output: ['audio', 'text'],
    contextLimit: 16384,
    temperature: true,
  }),
  audioModel('gemini-3.1-flash-live-preview', 'Gemini 3.1 Flash Live Preview', 'google', {
    protocols: AUDIO_ALL,
    input: ['text', 'image', 'video', 'audio'],
    output: ['text', 'audio'],
    contextLimit: 131072,
    outputLimit: 65536,
    temperature: true,
  }),
  // Qwen
  audioModel('qwen3-tts-flash', 'Qwen3-TTS Flash', 'qwen', { protocols: AUDIO_SPEECH }),
  audioModel('qwen3-asr-flash', 'Qwen3-ASR Flash', 'qwen', {
    protocols: AUDIO_TRANSCRIPTIONS,
    input: ['audio'],
    output: ['text'],
    contextLimit: 53248,
  }),
  audioModel('qwen3-omni-flash-realtime', 'Qwen3-Omni Flash Realtime', 'qwen', {
    protocols: AUDIO_ALL,
    input: ['text', 'image', 'audio', 'video'],
    output: ['text', 'audio'],
    contextLimit: 65536,
    temperature: true,
  }),
  audioModel(
    'qwen3-livetranslate-flash-realtime',
    'Qwen3-LiveTranslate Flash Realtime',
    'qwen',
    {
      protocols: AUDIO_ALL,
      input: ['text', 'image', 'audio', 'video'],
      output: ['text', 'audio'],
      contextLimit: 53248,
      temperature: true,
    },
  ),
  audioModel('qwen-omni-turbo-realtime', 'Qwen-Omni Turbo Realtime', 'qwen', {
    protocols: AUDIO_ALL,
    input: ['text', 'image', 'audio'],
    output: ['text', 'audio'],
    contextLimit: 32768,
    temperature: true,
  }),
  // Mistral
  audioModel('voxtral-mini-tts-latest', 'Voxtral Mini TTS (latest)', 'mistral', {
    protocols: AUDIO_SPEECH,
    contextLimit: 8192,
  }),
  audioModel('voxtral-mini-latest', 'Voxtral Mini (latest)', 'mistral', {
    protocols: AUDIO_TRANSCRIPTIONS,
    input: ['audio'],
    output: ['text'],
    contextLimit: 8192,
  }),
  // StepFun
  audioModel('stepaudio-2.5-tts', 'StepAudio 2.5 TTS', 'step', {
    protocols: AUDIO_SPEECH,
    contextLimit: 8192,
  }),
  audioModel('stepaudio-2.5-asr', 'StepAudio 2.5 ASR', 'step', {
    protocols: AUDIO_TRANSCRIPTIONS,
    input: ['audio'],
    output: ['text'],
    contextLimit: 8192,
  }),
  audioModel('step-tts-2', 'Step TTS 2', 'step', {
    protocols: AUDIO_SPEECH,
    contextLimit: 8192,
  }),
  // Xiaomi
  audioModel('mimo-v2.5-tts', 'MiMo-V2.5-TTS', 'xiaomi', {
    protocols: AUDIO_SPEECH,
    contextLimit: 8192,
  }),
  audioModel('mimo-v2.5-tts-voicedesign', 'MiMo-V2.5-TTS-VoiceDesign', 'xiaomi', {
    protocols: AUDIO_SPEECH,
    contextLimit: 8192,
  }),
  audioModel('mimo-v2.5-tts-voiceclone', 'MiMo-V2.5-TTS-VoiceClone', 'xiaomi', {
    protocols: AUDIO_SPEECH,
    contextLimit: 8192,
  }),
  // MiniMax
  audioModel('speech-02-hd', 'Speech-02 HD', 'minimax', { protocols: AUDIO_SPEECH }),
  audioModel('speech-02-turbo', 'Speech-02 Turbo', 'minimax', { protocols: AUDIO_SPEECH }),
  // Nvidia
  audioModel('nvidia/magpie-tts-zeroshot', 'Magpie TTS Zeroshot', 'nvidia', {
    protocols: AUDIO_SPEECH,
    input: ['text', 'audio'],
    contextLimit: 8192,
  }),
];

const DECISION_MODELS: readonly NonChatPresetModel[] = [
  {
    id: 'decider',
    name: 'Decider',
    developer: 'other',
    modelType: 'systemone',
    compatibleModelTypes: ['decisions'],
    protocols: ['typesafe-systemone', 'openai-decisions'],
    modalities: { input: ['text'], output: ['text'] },
    temperature: false,
  },
  {
    id: 'system-one',
    name: 'System One',
    developer: 'other',
    modelType: 'systemone',
    protocols: ['typesafe-systemone'],
    modalities: { input: ['text'], output: ['text'] },
    temperature: false,
  },
];

/** Remote URL for fetching the latest non-chat preset models JSON. */
export const NON_CHAT_PRESET_MODELS_REMOTE_URL =
  'https://raw.githubusercontent.com/coulsontl/ai-toolbox/main/tauri/resources/non_chat_preset_models.json';

const DEFAULT_NON_CHAT_PRESET_MODELS: readonly NonChatPresetModel[] = [
  ...EMBEDDING_MODELS,
  ...RERANK_MODELS,
  ...IMAGE_MODELS,
  ...VIDEO_MODELS,
  ...AUDIO_MODELS,
  ...DECISION_MODELS,
];

const NON_CHAT_MODEL_TYPES: ReadonlySet<string> = new Set([
  'embedding',
  'rerank',
  'image',
  'video',
  'audio',
  'systemone',
  'decisions',
]);

const clonePreset = (preset: NonChatPresetModel): NonChatPresetModel => ({
  ...preset,
  protocols: [...preset.protocols],
  modalities: {
    input: [...preset.modalities.input],
    output: [...preset.modalities.output],
  },
  ...(preset.compatibleModelTypes
    ? { compatibleModelTypes: [...preset.compatibleModelTypes] }
    : {}),
});

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

const readNonEmptyString = (value: unknown): string | null => {
  if (typeof value !== 'string') {
    return null;
  }
  const trimmed = value.trim();
  return trimmed ? trimmed : null;
};

const readNonEmptyStringArray = (value: unknown): string[] | null => {
  if (!Array.isArray(value)) {
    return null;
  }
  const result: string[] = [];
  for (const item of value) {
    const text = readNonEmptyString(item);
    if (!text) {
      return null;
    }
    if (!result.includes(text)) {
      result.push(text);
    }
  }
  return result.length > 0 ? result : null;
};

const readOptionalPositiveNumber = (value: unknown): number | undefined =>
  typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : undefined;

const readOptionalBoolean = (value: unknown): boolean | undefined =>
  typeof value === 'boolean' ? value : undefined;

const sanitizeNonChatPresetModel = (raw: unknown): NonChatPresetModel | null => {
  if (!isRecord(raw)) {
    return null;
  }
  const id = readNonEmptyString(raw.id);
  const name = readNonEmptyString(raw.name);
  const developer = readNonEmptyString(raw.developer);
  const modelType = readNonEmptyString(raw.modelType);
  if (!id || !name || !developer || !modelType || !NON_CHAT_MODEL_TYPES.has(modelType)) {
    return null;
  }
  const protocols = readNonEmptyStringArray(raw.protocols);
  if (!protocols) {
    return null;
  }
  const modalities = raw.modalities;
  if (!isRecord(modalities)) {
    return null;
  }
  const input = readNonEmptyStringArray(modalities.input);
  const output = readNonEmptyStringArray(modalities.output);
  if (!input || !output) {
    return null;
  }

  const preset: NonChatPresetModel = {
    id,
    name,
    developer: developer as ModelRouteDeveloper,
    modelType: modelType as NonChatModelRouteModelType,
    protocols: protocols as CustomChannelProtocol[],
    modalities: { input, output },
  };

  if (raw.compatibleModelTypes !== undefined) {
    const compatible = readNonEmptyStringArray(raw.compatibleModelTypes);
    if (compatible && compatible.every((type) => NON_CHAT_MODEL_TYPES.has(type))) {
      preset.compatibleModelTypes = compatible as NonChatModelRouteModelType[];
    }
  }
  const contextLimit = readOptionalPositiveNumber(raw.contextLimit);
  if (contextLimit !== undefined) {
    preset.contextLimit = contextLimit;
  }
  const outputLimit = readOptionalPositiveNumber(raw.outputLimit);
  if (outputLimit !== undefined) {
    preset.outputLimit = outputLimit;
  }
  const vision = readOptionalBoolean(raw.vision);
  if (vision !== undefined) {
    preset.vision = vision;
  }
  const temperature = readOptionalBoolean(raw.temperature);
  if (temperature !== undefined) {
    preset.temperature = temperature;
  }
  return preset;
};

const sanitizeNonChatPresetModels = (raw: unknown): NonChatPresetModel[] => {
  if (!Array.isArray(raw)) {
    return [];
  }
  const seenIds = new Set<string>();
  const cleaned: NonChatPresetModel[] = [];
  for (const entry of raw) {
    const preset = sanitizeNonChatPresetModel(entry);
    if (!preset) {
      continue;
    }
    const key = preset.id.toLowerCase();
    if (seenIds.has(key)) {
      continue;
    }
    seenIds.add(key);
    cleaned.push(preset);
  }
  return cleaned;
};

const createDefaultNonChatPresetModels = (): NonChatPresetModel[] =>
  DEFAULT_NON_CHAT_PRESET_MODELS.map(clonePreset);

/**
 * Every curated non-chat preset, grouped by capability in pick-list order.
 *
 * Mutated in place by `updateNonChatPresetModels` / reset by
 * `resetNonChatPresetModelsToDefaults` so existing imports stay valid.
 */
export const NON_CHAT_PRESET_MODELS: NonChatPresetModel[] = createDefaultNonChatPresetModels();

let nonChatPresetsById = new Map<string, NonChatPresetModel>();

const rebuildNonChatPresetIndex = () => {
  nonChatPresetsById = new Map(
    NON_CHAT_PRESET_MODELS.map((preset) => [preset.id.trim().toLowerCase(), preset]),
  );
};

rebuildNonChatPresetIndex();

/** Case-insensitive lookup against the live (hot-updated) non-chat presets. */
export function findCuratedNonChatPresetById(id: string): NonChatPresetModel | undefined {
  const key = id.trim().toLowerCase();
  if (!key) {
    return undefined;
  }
  return nonChatPresetsById.get(key);
}

/**
 * Replace the live non-chat preset list from a cached / remote payload.
 *
 * Invalid entries and unknown fields are ignored, duplicate ids keep the first
 * occurrence, and an empty sanitized result leaves the current data untouched.
 */
export function updateNonChatPresetModels(raw: unknown): boolean {
  const cleaned = sanitizeNonChatPresetModels(raw);
  if (cleaned.length === 0) {
    return false;
  }
  NON_CHAT_PRESET_MODELS.length = 0;
  NON_CHAT_PRESET_MODELS.push(...cleaned);
  rebuildNonChatPresetIndex();
  return true;
}

/** Restore the compile-time default presets (used by tests and recovery). */
export function resetNonChatPresetModelsToDefaults(): void {
  NON_CHAT_PRESET_MODELS.length = 0;
  NON_CHAT_PRESET_MODELS.push(...createDefaultNonChatPresetModels());
  rebuildNonChatPresetIndex();
}
