import assert from 'node:assert/strict';
import { readFile, readdir } from 'node:fs/promises';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../..');
const servicesDir = path.join(repoRoot, 'web', 'services');
// Native CLIs register in `lib.rs`; plugin CLI agents register through the
// dedicated `plugins::invoke_handler` (Windows main-thread stack). Either
// registration file is a valid home for a prompt command.
const commandRegistrationPaths = [
  path.join(repoRoot, 'tauri', 'src', 'lib.rs'),
  path.join(repoRoot, 'tauri', 'src', 'plugins', 'mod.rs'),
];

test('every prompt api declares a disable command registered by the backend', async () => {
  const serviceFiles = (await readdir(servicesDir)).filter(
    (name) => name.endsWith('PromptApi.ts') && name !== 'globalPromptApi.ts',
  );

  assert.ok(
    serviceFiles.length >= 11,
    'expected every tool prompt api service file to exist',
  );

  const registrations = (
    await Promise.all(commandRegistrationPaths.map((file) => readFile(file, 'utf-8')))
  ).join('\n');
  const problems: string[] = [];

  for (const filename of serviceFiles) {
    const content = await readFile(path.join(servicesDir, filename), 'utf-8');
    const disableMatch = content.match(/disable: '([a-z_]+)'/);
    if (!disableMatch) {
      problems.push(`${filename}: missing disable command name`);
      continue;
    }
    const commandName = disableMatch[1];
    if (!registrations.includes(`${commandName},`)) {
      problems.push(
        `${filename}: command '${commandName}' is not registered in tauri/src/lib.rs or tauri/src/plugins/mod.rs`,
      );
    }
  }

  assert.deepEqual(problems, []);
});
