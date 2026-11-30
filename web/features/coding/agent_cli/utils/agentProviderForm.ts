import type { AgentApiFormat } from '@/services/pluginAgentsApi';

/**
 * The wire protocols an agent provider can speak; mirrors the backend enum
 * (`AgentApiFormat` on the wire, `AiProtocol` on the Rust side).
 */
export const API_FORMAT_VALUES: AgentApiFormat[] = [
  'openai_chat',
  'openai_responses',
  'anthropic',
  'gemini',
];

/** One model id per line; blank lines and duplicates are dropped. */
export function parseModelIds(value: string): string[] {
  const seen = new Set<string>();
  for (const line of value.split(/\r?\n/)) {
    const id = line.trim();
    if (id) {
      seen.add(id);
    }
  }
  return [...seen];
}
