/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  CUSTOM_CHANNEL_CHAT_PROTOCOLS,
  CUSTOM_CHANNEL_PROTOCOLS,
} from '../../../../../features/coding/plugins/utils/customChannelHelpers.ts';
import { NON_CHAT_PRESET_MODELS } from '../../../../../features/coding/plugins/utils/nonChatPresetModels.ts';

const ALLOWED_INPUT_MODALITIES = new Set(['text', 'image', 'audio', 'video', 'pdf']);
const ALLOWED_OUTPUT_MODALITIES = new Set(['text', 'image', 'audio', 'video']);

test('NON_CHAT_PRESET_MODELS keeps every id globally unique (case-insensitive)', () => {
  const seen = new Map<string, string>();
  for (const preset of NON_CHAT_PRESET_MODELS) {
    const key = preset.id.trim().toLowerCase();
    assert.notEqual(key, '', 'preset id must not be blank');
    assert.equal(
      seen.has(key),
      false,
      `duplicate preset id "${preset.id}" collides with "${seen.get(key)}"`,
    );
    seen.set(key, preset.id);
  }
});

test('NON_CHAT_PRESET_MODELS covers every non-chat type and capability protocol', () => {
  assert.ok(NON_CHAT_PRESET_MODELS.length > 100);

  const modelTypes = new Set(NON_CHAT_PRESET_MODELS.map((preset) => preset.modelType));
  assert.deepEqual(
    [...modelTypes].sort(),
    ['audio', 'embedding', 'image', 'rerank', 'systemone', 'video'],
  );

  const compatibleTypes = new Set(
    NON_CHAT_PRESET_MODELS.flatMap((preset) => preset.compatibleModelTypes ?? []),
  );
  assert.deepEqual([...compatibleTypes], ['decisions']);

  const allNonChatTypes = [
    'embedding',
    'rerank',
    'image',
    'video',
    'audio',
    'systemone',
    'decisions',
  ] as const;
  for (const modelType of allNonChatTypes) {
    const matching = NON_CHAT_PRESET_MODELS.filter((preset) =>
      preset.modelType === modelType
      || (preset.compatibleModelTypes ?? []).some((type) => type === modelType));
    assert.ok(matching.length > 0, `model type ${modelType} must offer presets`);
  }

  const nonChatProtocols = CUSTOM_CHANNEL_PROTOCOLS.filter(
    (protocol) => !CUSTOM_CHANNEL_CHAT_PROTOCOLS.includes(protocol),
  );
  assert.equal(nonChatProtocols.length, 13);
  for (const protocol of nonChatProtocols) {
    const matching = NON_CHAT_PRESET_MODELS.filter((preset) =>
      preset.protocols.includes(protocol));
    assert.ok(matching.length > 0, `protocol ${protocol} must offer at least one preset`);
  }

  const decider = NON_CHAT_PRESET_MODELS.find((preset) => preset.id === 'decider');
  assert.ok(decider, 'decider preset must exist');
  assert.equal(decider.modelType, 'systemone');
  assert.deepEqual(decider.compatibleModelTypes, ['decisions']);
  assert.deepEqual(decider.protocols, ['typesafe-systemone', 'openai-decisions']);
  assert.equal(decider.developer, 'other');

  const systemOne = NON_CHAT_PRESET_MODELS.find((preset) => preset.id === 'system-one');
  assert.ok(systemOne, 'system-one preset must exist');
  assert.equal(systemOne.modelType, 'systemone');
  assert.deepEqual(systemOne.protocols, ['typesafe-systemone']);
  assert.equal(systemOne.developer, 'other');
});

test('NON_CHAT_PRESET_MODELS entries carry valid modalities, protocols and metadata', () => {
  const protocolSet = new Set<string>(CUSTOM_CHANNEL_PROTOCOLS);
  const chatProtocolSet = new Set<string>(CUSTOM_CHANNEL_CHAT_PROTOCOLS);
  const outputModalitiesSeen = new Set<string>();

  for (const preset of NON_CHAT_PRESET_MODELS) {
    assert.notEqual(preset.name.trim(), '', `${preset.id} must have a name`);
    assert.notEqual(preset.developer.trim(), '', `${preset.id} must have a developer`);
    assert.notEqual(preset.modelType as string, 'chat');
    assert.ok(preset.protocols.length > 0, `${preset.id} must list protocols`);
    assert.equal(
      new Set(preset.protocols).size,
      preset.protocols.length,
      `${preset.id} protocols must not repeat`,
    );
    for (const protocol of preset.protocols) {
      assert.ok(protocolSet.has(protocol), `${preset.id} has unknown protocol ${protocol}`);
      assert.equal(
        chatProtocolSet.has(protocol),
        false,
        `${preset.id} must not use chat protocol ${protocol}`,
      );
    }

    assert.ok(preset.modalities.input.length > 0, `${preset.id} needs input modalities`);
    assert.ok(preset.modalities.output.length > 0, `${preset.id} needs output modalities`);
    for (const modality of preset.modalities.input) {
      assert.ok(
        ALLOWED_INPUT_MODALITIES.has(modality),
        `${preset.id} has invalid input modality ${modality}`,
      );
    }
    for (const modality of preset.modalities.output) {
      assert.ok(
        ALLOWED_OUTPUT_MODALITIES.has(modality),
        `${preset.id} has invalid output modality ${modality}`,
      );
      outputModalitiesSeen.add(modality);
    }

    if (preset.contextLimit !== undefined) {
      assert.ok(preset.contextLimit > 0, `${preset.id} contextLimit must be positive`);
    }
    if (preset.outputLimit !== undefined) {
      assert.ok(preset.outputLimit > 0, `${preset.id} outputLimit must be positive`);
    }
    if (preset.compatibleModelTypes) {
      for (const type of preset.compatibleModelTypes) {
        assert.notEqual(type, 'chat');
      }
    }
  }

  assert.deepEqual([...outputModalitiesSeen].sort(), ['audio', 'image', 'text', 'video']);
  const sora = NON_CHAT_PRESET_MODELS.find((preset) => preset.id === 'sora-2');
  assert.ok(sora);
  assert.equal(sora.modelType, 'video');
  assert.deepEqual(sora.modalities.output, ['video']);
  const dallE = NON_CHAT_PRESET_MODELS.find((preset) => preset.id === 'dall-e-3');
  assert.ok(dallE);
  assert.equal(dallE.modelType, 'image');
  assert.deepEqual(dallE.protocols, ['openai-image-generation']);
  assert.deepEqual(dallE.modalities.output, ['image']);
});

test('NON_CHAT_PRESET_MODELS annotates vendor protocol capabilities', () => {
  const byId = new Map(NON_CHAT_PRESET_MODELS.map((preset) => [preset.id, preset]));
  assert.deepEqual(byId.get('jina-embeddings-v4')?.protocols, [
    'jina-embeddings',
    'openai-embeddings',
  ]);
  assert.deepEqual(byId.get('gemini-embedding-2')?.protocols, [
    'gemini-embeddings',
    'openai-embeddings',
  ]);
  assert.deepEqual(byId.get('jina-reranker-v3')?.protocols, ['jina-rerank']);
  assert.deepEqual(byId.get('gpt-image-2')?.protocols, [
    'openai-image-generation',
    'openai-image-edit',
  ]);
  assert.deepEqual(byId.get('doubao-seedance-2-5-260628')?.protocols, [
    'seedance-video',
    'openai-video',
  ]);
  assert.deepEqual(byId.get('sora-2')?.protocols, ['openai-video']);
  assert.deepEqual(byId.get('whisper-1')?.protocols, [
    'openai-audio-transcriptions',
    'openai-audio-translations',
  ]);
  assert.deepEqual(byId.get('gpt-realtime-2.1')?.protocols, [
    'openai-audio-speech',
    'openai-audio-transcriptions',
    'openai-audio-translations',
  ]);
});
