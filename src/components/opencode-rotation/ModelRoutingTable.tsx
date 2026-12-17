import { Fragment, useMemo, useState } from "react";
import { ChevronDown, ChevronRight, RotateCcw } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import type {
  OpenCodeModelStatus,
  OpenCodeProviderId,
  OpenCodeRouteMode,
} from "@/types";
import {
  ROUTE_MODE_LABELS,
  formatAutoPreference,
  lastRouteLabel,
  providerLabel,
} from "./format";

type ModelFilter = "all" | "shared" | "cmd-only" | "go-only";

interface ModelRoutingTableProps {
  models: OpenCodeModelStatus[];
  busy: string | null;
  onModeChange: (alias: string, mode: OpenCodeRouteMode) => void;
  onVisibleChange: (alias: string, visible: boolean) => void;
  onVolumeChange: (
    provider: OpenCodeProviderId,
    alias: string,
    value: number | null,
  ) => void;
  onVolumeReset: (provider: OpenCodeProviderId, alias: string) => void;
  onUpdateModel: (
    alias: string,
    displayName: string,
    goModelId: string | null,
    cmdModelId: string | null,
  ) => void;
}

function matchesFilter(model: OpenCodeModelStatus, filter: ModelFilter) {
  switch (filter) {
    case "shared":
      return Boolean(model.goModelId) && Boolean(model.cmdModelId);
    case "cmd-only":
      return Boolean(model.cmdModelId) && !model.goModelId;
    case "go-only":
      return Boolean(model.goModelId) && !model.cmdModelId;
    case "all":
      return true;
  }
}

function VolumeEditor({
  model,
  provider,
  value,
  disabled,
  onCommit,
  onReset,
}: {
  model: OpenCodeModelStatus;
  provider: OpenCodeProviderId;
  value: number | undefined;
  disabled: boolean;
  onCommit: (value: number | null) => void;
  onReset: () => void;
}) {
  const defaultText = value == null ? "" : String(value);
  const resetLabel = `Reset ${model.alias} ${providerLabel(provider)} volume`;
  return (
    <div className="mt-1 flex items-center gap-1">
      <span className="text-caption text-fg-3">$</span>
      <Input
        key={`${model.alias}-${provider}-${value ?? "none"}`}
        type="number"
        min={0}
        step="0.01"
        defaultValue={defaultText}
        placeholder="—"
        className="h-7 w-20 px-1.5 text-caption"
        aria-label={`${model.alias} ${providerLabel(provider)} monthly volume`}
        disabled={disabled}
        onBlur={(event) => {
          const raw = event.currentTarget.value.trim();
          if (raw === "") {
            if (value != null) onCommit(null);
            return;
          }
          const parsed = Number(raw);
          if (!Number.isFinite(parsed) || parsed < 0) {
            event.currentTarget.value = defaultText;
            return;
          }
          if (value == null || Math.abs(parsed - value) > 1e-9) {
            onCommit(parsed);
          }
        }}
      />
      <Button
        type="button"
        variant="ghost"
        size="icon-compact"
        aria-label={resetLabel}
        title="Reset to published volume"
        disabled={disabled || !model.builtin}
        onClick={onReset}
      >
        <RotateCcw className="h-3.5 w-3.5" />
      </Button>
    </div>
  );
}

function ModelAdvancedEditor({
  model,
  disabled,
  onSave,
}: {
  model: OpenCodeModelStatus;
  disabled: boolean;
  onSave: (
    displayName: string,
    goModelId: string | null,
    cmdModelId: string | null,
  ) => void;
}) {
  const [displayName, setDisplayName] = useState(model.displayName);
  const [goModelId, setGoModelId] = useState(model.goModelId ?? "");
  const [cmdModelId, setCmdModelId] = useState(model.cmdModelId ?? "");
  return (
    <tr className="border-b border-border bg-subtle/40">
      <td colSpan={7} className="px-3 py-3">
        <div className="grid gap-3 md:grid-cols-[1fr_1fr_1fr_auto] md:items-end">
          <label className="space-y-1 text-caption text-fg-2">
            <span>Display name</span>
            <Input
              aria-label={`Display name for ${model.alias}`}
              value={displayName}
              onChange={(event) => setDisplayName(event.target.value)}
              disabled={disabled}
            />
          </label>
          <label className="space-y-1 text-caption text-fg-2">
            <span>OpenCode Go model ID</span>
            <Input
              aria-label={`OpenCode Go model ID for ${model.alias}`}
              value={goModelId}
              onChange={(event) => setGoModelId(event.target.value)}
              disabled={disabled}
            />
          </label>
          <label className="space-y-1 text-caption text-fg-2">
            <span>Command Code model ID</span>
            <Input
              aria-label={`Command Code model ID for ${model.alias}`}
              value={cmdModelId}
              onChange={(event) => setCmdModelId(event.target.value)}
              disabled={disabled}
            />
          </label>
          <Button
            type="button"
            variant="neutral"
            size="compact"
            disabled={disabled}
            onClick={() => {
              const trimmedName = displayName.trim();
              const go = goModelId.trim() || null;
              const cmd = cmdModelId.trim() || null;
              if (!trimmedName || (!go && !cmd)) return;
              onSave(trimmedName, go, cmd);
            }}
          >
            Save model
          </Button>
        </div>
      </td>
    </tr>
  );
}

export function ModelRoutingTable({
  models,
  busy,
  onModeChange,
  onVisibleChange,
  onVolumeChange,
  onVolumeReset,
  onUpdateModel,
}: ModelRoutingTableProps) {
  const [search, setSearch] = useState("");
  const [filter, setFilter] = useState<ModelFilter>("all");
  const [expandedAlias, setExpandedAlias] = useState<string | null>(null);

  const filtered = useMemo(() => {
    const query = search.trim().toLowerCase();
    return models.filter((model) => {
      if (!matchesFilter(model, filter)) return false;
      if (!query) return true;
      return (
        model.alias.toLowerCase().includes(query) ||
        model.displayName.toLowerCase().includes(query) ||
        (model.goModelId ?? "").toLowerCase().includes(query) ||
        (model.cmdModelId ?? "").toLowerCase().includes(query)
      );
    });
  }, [filter, models, search]);

  return (
    <div className="space-y-3">
      <div className="flex flex-wrap items-center gap-2">
        <Input
          aria-label="Search models"
          placeholder="Search models"
          value={search}
          onChange={(event) => setSearch(event.target.value)}
          className="max-w-xs"
        />
        <select
          aria-label="Model filter"
          value={filter}
          onChange={(event) => setFilter(event.target.value as ModelFilter)}
          className="h-control rounded-control border border-border-strong bg-surface px-2.5 text-body text-fg-1"
        >
          <option value="all">All models</option>
          <option value="shared">Shared rolling</option>
          <option value="cmd-only">Command Code only</option>
          <option value="go-only">OpenCode Go only</option>
        </select>
        <span className="text-caption text-fg-2">
          {filtered.length} of {models.length} models
        </span>
      </div>

      <div className="max-h-[620px] overflow-auto rounded-panel border border-border">
        <table className="w-full min-w-[960px] border-collapse text-left text-caption">
          <thead className="sticky top-0 z-10 bg-surface text-fg-2 shadow-[inset_0_-1px_0_var(--border)]">
            <tr>
              <th className="px-3 py-2 font-medium">Model</th>
              <th className="px-3 py-2 font-medium">OpenCode Go</th>
              <th className="px-3 py-2 font-medium">Command Code</th>
              <th className="px-3 py-2 font-medium">Auto preference</th>
              <th className="px-3 py-2 font-medium">Mode</th>
              <th className="px-3 py-2 font-medium">Visible</th>
              <th className="px-3 py-2 font-medium">Last route</th>
            </tr>
          </thead>
          <tbody>
            {filtered.length === 0 ? (
              <tr>
                <td colSpan={7} className="px-3 py-8 text-center text-fg-2">
                  No models match the current filter.
                </td>
              </tr>
            ) : (
              filtered.map((model) => {
                const rowDisabled = busy !== null;
                const expanded = expandedAlias === model.alias;
                const busyThis = busy === `model-${model.alias}`;
                return (
                  <Fragment key={model.alias}>
                    <tr className="border-b border-border align-top last:border-0">
                      <td className="px-3 py-2.5">
                        <div className="flex flex-wrap items-center gap-1.5">
                          <span className="font-medium text-fg-1">
                            {model.displayName}
                          </span>
                          {model.routeOnly ? (
                            <Badge
                              variant="outline"
                              className="h-4 px-1.5 text-[10px]"
                            >
                              Route only
                            </Badge>
                          ) : null}
                          {!model.visible ? (
                            <Badge
                              variant="outline"
                              className="h-4 px-1.5 text-[10px] text-fg-3"
                            >
                              Hidden
                            </Badge>
                          ) : null}
                        </div>
                        <code className="mt-0.5 block text-[11px] text-fg-2">
                          {model.alias}
                        </code>
                      </td>
                      <td className="px-3 py-2.5">
                        {model.goModelId ? (
                          <>
                            <code className="block break-all text-[11px] text-fg-2">
                              {model.goModelId}
                            </code>
                            <VolumeEditor
                              model={model}
                              provider="opencode-go"
                              value={model.goMonthlyUsd}
                              disabled={rowDisabled}
                              onCommit={(value) =>
                                onVolumeChange(
                                  "opencode-go",
                                  model.alias,
                                  value,
                                )
                              }
                              onReset={() =>
                                onVolumeReset("opencode-go", model.alias)
                              }
                            />
                          </>
                        ) : (
                          <span className="text-fg-3">—</span>
                        )}
                      </td>
                      <td className="px-3 py-2.5">
                        {model.cmdModelId ? (
                          <>
                            <code className="block break-all text-[11px] text-fg-2">
                              {model.cmdModelId}
                            </code>
                            <VolumeEditor
                              model={model}
                              provider="command-code"
                              value={model.cmdMonthlyUsd}
                              disabled={rowDisabled}
                              onCommit={(value) =>
                                onVolumeChange(
                                  "command-code",
                                  model.alias,
                                  value,
                                )
                              }
                              onReset={() =>
                                onVolumeReset("command-code", model.alias)
                              }
                            />
                          </>
                        ) : (
                          <span className="text-fg-3">—</span>
                        )}
                      </td>
                      <td className="px-3 py-2.5 text-fg-1">
                        {formatAutoPreference(model)}
                      </td>
                      <td className="px-3 py-2.5">
                        <select
                          aria-label={`Mode for ${model.alias}`}
                          value={model.mode}
                          disabled={rowDisabled || Boolean(model.routeOnly)}
                          onChange={(event) =>
                            onModeChange(
                              model.alias,
                              event.target.value as OpenCodeRouteMode,
                            )
                          }
                          className="h-7 rounded-control border border-border-strong bg-surface px-2 text-caption text-fg-1 disabled:opacity-60"
                        >
                          {Object.entries(ROUTE_MODE_LABELS).map(
                            ([value, label]) => (
                              <option key={value} value={value}>
                                {label}
                              </option>
                            ),
                          )}
                        </select>
                      </td>
                      <td className="px-3 py-2.5">
                        <Switch
                          size="sm"
                          aria-label={`Visible in OpenCode for ${model.alias}`}
                          checked={model.visible}
                          disabled={rowDisabled}
                          onCheckedChange={(visible) =>
                            onVisibleChange(model.alias, visible)
                          }
                        />
                      </td>
                      <td className="px-3 py-2.5">
                        <div className="flex items-start justify-between gap-2">
                          <span className="text-fg-2">
                            {lastRouteLabel(model.lastRoute)}
                          </span>
                          <Button
                            type="button"
                            variant="ghost"
                            size="icon-compact"
                            aria-label={`Edit model ${model.alias}`}
                            title="Edit model IDs and display name"
                            disabled={busyThis}
                            onClick={() =>
                              setExpandedAlias(expanded ? null : model.alias)
                            }
                          >
                            {expanded ? (
                              <ChevronDown className="h-3.5 w-3.5" />
                            ) : (
                              <ChevronRight className="h-3.5 w-3.5" />
                            )}
                          </Button>
                        </div>
                      </td>
                    </tr>
                    {expanded ? (
                      <ModelAdvancedEditor
                        model={model}
                        disabled={rowDisabled}
                        onSave={(displayName, goModelId, cmdModelId) => {
                          onUpdateModel(
                            model.alias,
                            displayName,
                            goModelId,
                            cmdModelId,
                          );
                          setExpandedAlias(null);
                        }}
                      />
                    ) : null}
                  </Fragment>
                );
              })
            )}
          </tbody>
        </table>
      </div>
    </div>
  );
}
