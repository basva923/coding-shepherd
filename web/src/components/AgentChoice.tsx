// Choosing what a conversation runs with: the agent, one of its models, how
// hard that reasons and, where it has more than one, its context window. Each
// may be left to a default. Used for the defaults themselves (Settings) and
// for what the runs of a routine work with.

import { KNOWN_AGENTS, agentLabel, tierLabel } from '../lib';
import type { ModelInfo, Worker } from '../types';
import { FieldGroup } from '../ui';

/** The agents the given workers offer, the real ones first. */
export function agentsOf(workers: Worker[]): string[] {
  const names = new Set(workers.flatMap((w) => w.info.backends.map((b) => b.name)));
  return [...names].sort((a, b) => Number(a === 'mock') - Number(b === 'mock') || a.localeCompare(b));
}

/** What a default agent can be: the known agents always (a worker that
 *  offers one may connect later), then whatever else the workers offer. */
function agentChoices(offered: string[], chosen: string): string[] {
  return [...new Set([...KNOWN_AGENTS, ...offered.filter((name) => name !== 'mock'), ...offered, ...(chosen ? [chosen] : [])])];
}

/** Every model the given workers' agents offer (only `agent`'s when one is chosen), once each. */
function modelsOf(workers: Worker[], agent = ''): ModelInfo[] {
  const seen = new Map<string, ModelInfo>();
  for (const worker of workers) {
    for (const backend of worker.info.backends) {
      if (agent && backend.name !== agent) continue;
      // The scripted test agent's models are not something to default to,
      // unless it is the agent chosen.
      if (!agent && backend.name === 'mock' && workers.some((w) => w.info.backends.some((b) => b.name !== 'mock' && b.models.length))) continue;
      for (const model of backend.models) if (!seen.has(model.id)) seen.set(model.id, model);
    }
  }
  return [...seen.values()];
}

export interface Choice {
  agent: string;
  model: string;
  effort: string;
  tier: string;
}

export function AgentChoice({
  label,
  hint,
  agents,
  absent,
  workers,
  choice,
  fallback,
  onChange,
}: {
  label: string;
  hint: string;
  agents: string[];
  /** Said of an agent no worker offers right now. */
  absent: string;
  workers: Worker[];
  choice: Choice;
  /** What an empty choice comes to, where that is known: the owner's default agent, and the model that is their default. */
  fallback?: { agent: string; model: string };
  onChange: (choice: Choice) => void;
}) {
  const { agent, model, effort, tier } = choice;
  const models = modelsOf(workers, agent || fallback?.agent);
  // The model that will serve: the one chosen, or what choosing none comes to.
  const usual = fallback && (models.find((m) => m.id === fallback.model) ?? models[0]);
  const serving = model ? models.find((m) => m.id === model) : usual;
  // A stored default stays selectable even while no worker that offers it is connected.
  const options = model && !models.some((m) => m.id === model) ? [{ id: model, name: `${model} (not offered right now)` } as ModelInfo, ...models] : models;
  const efforts = serving?.efforts ?? (model || usual ? [] : [...new Set(models.flatMap((m) => m.efforts ?? []))]);
  const effortOptions = effort && !efforts.includes(effort) ? [effort, ...efforts] : efforts;
  // Without a model, the windows of any model; named, as their sizes differ.
  const tiers = serving?.tiers ?? (model || usual ? [] : [...new Set(models.flatMap((m) => (m.tiers ?? []).map((t) => t.id)))].map((id) => ({ id })));
  const tierOptions = tier && !tiers.some((t) => t.id === tier) ? [{ id: tier }, ...tiers] : tiers;
  return (
    <FieldGroup label={label} hint={hint}>
      <div className="form-grid">
        <select aria-label={`${label}: agent`} value={agent} onChange={(event) => onChange({ agent: event.target.value, model: '', effort: '', tier: '' })}>
          <option value="">{fallback ? `Your default agent${fallback.agent ? ` (${agentLabel(fallback.agent)})` : ''}` : 'The first agent that is ready'}</option>
          {agentChoices(agents, agent).map((name) => (
            <option key={name} value={name}>
              {agentLabel(name)}
              {agents.includes(name) ? '' : ` (${absent})`}
            </option>
          ))}
        </select>
        <select aria-label={`${label}: model`} value={model} onChange={(event) => onChange({ agent, model: event.target.value, effort: '', tier: '' })}>
          <option value="">{fallback ? `Your default model${usual ? ` (${usual.name})` : ''}` : "The agent's default model"}</option>
          {options.map((m) => (
            <option key={m.id} value={m.id}>
              {m.name}
              {m.cost ? ` · ${m.cost}` : ''}
            </option>
          ))}
        </select>
        <select aria-label={`${label}: reasoning`} value={effort} disabled={effortOptions.length === 0} onChange={(event) => onChange({ agent, model, effort: event.target.value, tier })}>
          <option value="">{effortOptions.length === 0 ? 'Reasoning is not adjustable' : fallback ? 'Your default reasoning' : "The model's default reasoning"}</option>
          {effortOptions.map((e) => (
            <option key={e} value={e}>
              {e} reasoning
            </option>
          ))}
        </select>
        {tierOptions.length > 0 && (
          <select aria-label={`${label}: context window`} value={tier} onChange={(event) => onChange({ agent, model, effort, tier: event.target.value })}>
            <option value="">{fallback ? 'Your default context window' : "The model's default context window"}</option>
            {tierOptions.map((t) => (
              <option key={t.id} value={t.id}>
                {tierLabel(t)} context window
              </option>
            ))}
          </select>
        )}
      </div>
    </FieldGroup>
  );
}
