#!/usr/bin/env node

const { readFileSync } = require('node:fs');
const { rememberActiveState } = require('./codestory-runtime.cjs');

// Session start has no task. Keep diagnostics local and leave context empty.
try {
  const input = JSON.parse(readFileSync(0, 'utf8').replace(/^\uFEFF/, ''));
  // Copilot supplies the session source without an event name.
  const event = input.hook_event_name ??
    (['startup', 'resume', 'new'].includes(input.source) ? 'sessionStart' : null);
  const roots = input.workspace_roots;
  const cwd = input.cwd ?? (Array.isArray(roots) && roots.length === 1 ? roots[0] : null);
  if ((event === 'SessionStart' || event === 'sessionStart')
      && typeof cwd === 'string' && cwd) {
    rememberActiveState({
      event,
      cwd,
      source: input.source || input.trigger || null,
      codexThreadId: process.env.CODEX_THREAD_ID || null,
    });
  }
} catch {
  // A hook failure must not block the session.
}

process.stdout.write('{}');
