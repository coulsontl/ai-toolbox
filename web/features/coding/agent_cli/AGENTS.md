# CLI Agent Plugin Page

One generic page (`pages/PluginCliPage.tsx`) renders every plugin CLI agent. It is mounted at `/coding/agent/:agentId`, but the page reads the id from `location.pathname`: `KeepAliveOutlet` caches one component instance for the configured `/coding/agent` path, and `useParams` is not available inside that outlet.

## Data flow

- `plugin_agents_list` -> manifest metadata (`ui.cardStyle`, `gateway.protocol`, files, notice).
- `plugin_cli_providers_list` -> agent-scoped `cli_provider` rows.
- `plugin_cli_takeover_status` -> takeover state for the banner.
- The provider list reuses `ProviderListSection` plus one of the three fixed card styles (`CodexStyleCard` / `ClaudeStyleCard` / `OpenCodeStyleCard`) chosen by `ui.cardStyle`; compact mode uses `ProviderCompactCard` + `ProviderCardGrid`.
- Add/edit writes an `agent:<id>`-scoped provider. Applying calls `plugin_cli_provider_apply`, which invokes the plugin's `connect()` and patches the agent's own config files.
- The provider form's `apiFormat` (`openai_chat` / `openai_responses` / `anthropic` / `gemini`) selects the upstream protocol; the backend maps it to `AiProtocol` and the auth strategy.
- Fetch/sync models rewrite the stored row; when the edit dialog is open its `modelIds` / `defaultModel` fields must be refreshed from the new record. Editing the applied provider's default model re-runs `plugin_cli_provider_apply`.
- `PluginPanelSlot slot="agents"` hosts marketplace panels registered for agents, with `contextExtra={ agentId, cliKey }`.

## Dynamic tabs

`MainLayout` merges `plugins_list_cli_targets()` entries whose `mode === 'agent_cli'` into the coding tabs and refreshes on `config-changed` / `plugins-updated`. Agent tabs follow the agent's enabled switch (default enabled) rather than `visibleTabs`; disabling an agent restores its direct config and removes the tab on the next event.

## Constraints

- Do not lowercase `agent:<id>`: plugin ids are case-sensitive in the command layer.
- The page must never touch the agent's config files directly; every write goes through the takeover commands so backups and drift detection stay authoritative.
- Delete is blocked for the applied provider until the user restores direct mode; batch selection also excludes it and shows the reason on the card.
- Diagnostics carry `title` / `message` as strings or `{ zh, en }`; render the localized text, never the raw `notice.code` as the heading.
- "Open folder" uses `AgentFileInfo.resolvedPath` (absolute), not the display `path` that may contain `~`.
- i18n keys live under `agentCli.*`; keep literal `t('...')` calls so `pnpm run i18n:check` can see them.
