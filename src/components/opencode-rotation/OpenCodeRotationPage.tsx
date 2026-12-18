import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { ArrowLeftRight, Loader2, Pause, Play, RefreshCw } from "lucide-react";
import { AppPageHeader } from "@/components/shell/AppPageHeader";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { opencodeRotationApi } from "@/lib/api";
import type {
  OpenCodeProviderId,
  OpenCodeProviderStatus,
  OpenCodeQuotaWindow,
  OpenCodeRotationStatus,
} from "@/types";
import { ModelRoutingTable } from "./ModelRoutingTable";
import {
  formatRemaining,
  formatReset,
  formatTime,
  keyStateLabel,
  providerStateLabel,
  summaryStateLabel,
} from "./format";

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function clampFloor(raw: string, previous: number): number {
  const parsed = Number(raw);
  if (!Number.isFinite(parsed)) return previous;
  return Math.max(0, Math.min(99, Math.round(parsed)));
}

function QuotaMeter({
  label,
  window,
}: {
  label: string;
  window?: OpenCodeQuotaWindow;
}) {
  const remaining = window?.remainingPercent;
  const width =
    typeof remaining === "number" && Number.isFinite(remaining)
      ? Math.max(0, Math.min(100, remaining))
      : 0;
  return (
    <div className="space-y-1">
      <div className="flex items-center justify-between gap-2 text-caption">
        <span className="text-fg-2">{label}</span>
        <span className="font-medium text-fg-1">
          {formatRemaining(remaining)}
        </span>
      </div>
      <div className="h-1.5 overflow-hidden rounded-full bg-subtle">
        <div
          className={
            window?.exhausted
              ? "h-full rounded-full bg-danger"
              : "h-full rounded-full bg-action"
          }
          style={{ width: `${width}%` }}
        />
      </div>
      <div className="flex items-center justify-between gap-2 text-[11px] text-fg-3">
        <span>
          {window?.exhausted ? "Exhausted" : window ? "Active" : "Unknown"}
        </span>
        <span>
          {window?.resetsAt ? `Resets in ${formatReset(window.resetsAt)}` : "—"}
        </span>
      </div>
    </div>
  );
}

interface ProviderCardProps {
  provider: OpenCodeProviderStatus;
  busy: string | null;
  keyDraft: string;
  onKeyDraftChange: (value: string) => void;
  onSaveKey: () => void;
  onTestKey: () => void;
  onClearKey: () => void;
  onFloorChange: (
    provider: OpenCodeProviderId,
    window: "five-hour" | "weekly" | "monthly",
    percent: number,
  ) => void;
}

function ProviderCard({
  provider,
  busy,
  keyDraft,
  onKeyDraftChange,
  onSaveKey,
  onTestKey,
  onClearKey,
  onFloorChange,
}: ProviderCardProps) {
  const busyForProvider = busy !== null;
  const floorFields = [
    {
      key: "five-hour" as const,
      label: "5-hour",
      aria: "5-hour floor",
      value: provider.floors.fiveHour,
    },
    {
      key: "weekly" as const,
      label: "Weekly",
      aria: "weekly floor",
      value: provider.floors.weekly,
    },
    {
      key: "monthly" as const,
      label: "Monthly",
      aria: "monthly floor",
      value: provider.floors.monthly,
    },
  ];
  return (
    <section
      data-testid={`provider-card-${provider.id}`}
      className="space-y-4 rounded-panel border border-border bg-surface p-4"
    >
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div>
          <h3 className="m-0 text-body font-semibold text-fg-1">
            {provider.label}
          </h3>
          <span className="text-caption text-fg-3">
            Priority #{provider.priority}
          </span>
        </div>
        <Badge variant="outline">{providerStateLabel(provider.state)}</Badge>
      </div>

      <div className="space-y-2">
        <div className="flex flex-wrap items-center gap-2">
          <Input
            type="password"
            autoComplete="new-password"
            aria-label={`${provider.label} API key`}
            placeholder={
              provider.keyConfigured
                ? "Enter a new key to replace"
                : "Paste API key"
            }
            value={keyDraft}
            onChange={(event) => onKeyDraftChange(event.target.value)}
            className="min-w-[220px] flex-1"
            disabled={busyForProvider}
          />
          <Button
            type="button"
            variant="neutral"
            size="compact"
            disabled={busyForProvider || !keyDraft.trim()}
            onClick={onSaveKey}
          >
            Save & test
          </Button>
          <Button
            type="button"
            variant="outline"
            size="compact"
            disabled={busyForProvider || !provider.keyConfigured}
            onClick={onTestKey}
          >
            Test key
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="compact"
            disabled={busyForProvider || !provider.keyConfigured}
            onClick={onClearKey}
          >
            Clear key
          </Button>
        </div>
        <div className="text-caption text-fg-2">
          {provider.keyConfigured ? "Key configured · " : ""}
          {keyStateLabel(provider.keyState, provider.keyConfigured)}
        </div>
        {provider.keyError ? (
          <div className="text-caption text-danger">{provider.keyError}</div>
        ) : null}
      </div>

      <div className="grid gap-3 sm:grid-cols-3">
        {floorFields.map((field) => (
          <label key={field.key} className="space-y-1 text-caption text-fg-2">
            <span>{field.label} floor (% remaining)</span>
            <Input
              key={`${provider.id}-${field.key}-${field.value}`}
              type="number"
              min={0}
              max={99}
              defaultValue={field.value}
              aria-label={`${provider.label} ${field.aria}`}
              disabled={busyForProvider}
              onBlur={(event) => {
                const next = clampFloor(event.currentTarget.value, field.value);
                if (next !== field.value) {
                  onFloorChange(provider.id, field.key, next);
                } else {
                  event.currentTarget.value = String(field.value);
                }
              }}
            />
          </label>
        ))}
      </div>

      <div className="grid gap-3 sm:grid-cols-3">
        <QuotaMeter label="5-hour" window={provider.quota.fiveHour} />
        <QuotaMeter label="Weekly" window={provider.quota.weekly} />
        <QuotaMeter label="Monthly" window={provider.quota.monthly} />
      </div>

      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-caption text-fg-3">
        {provider.quota.stale ? (
          <Badge variant="outline" className="text-danger">
            Stale telemetry
          </Badge>
        ) : null}
        <span>Last poll {formatTime(provider.quota.polledAt)}</span>
        <span>Last success {formatTime(provider.quota.lastSuccessAt)}</span>
        {provider.cooldownUntil ? (
          <span>Cooldown until {formatTime(provider.cooldownUntil)}</span>
        ) : null}
        {provider.exhaustedUntil ? (
          <span>Exhausted until {formatTime(provider.exhaustedUntil)}</span>
        ) : null}
        {provider.quota.lastError ? (
          <span className="text-danger">{provider.quota.lastError}</span>
        ) : null}
      </div>
    </section>
  );
}

export function OpenCodeRotationPage() {
  const { t } = useTranslation();
  const [status, setStatus] = useState<OpenCodeRotationStatus | null>(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [keyDrafts, setKeyDrafts] = useState<Record<string, string>>({});

  useEffect(() => {
    let alive = true;
    const poll = async () => {
      try {
        const next = await opencodeRotationApi.status();
        if (!alive) return;
        setStatus(next);
        setError(null);
      } catch (loadError) {
        if (alive) setError(errorText(loadError));
      } finally {
        if (alive) setLoading(false);
      }
    };
    void poll();
    const timer = window.setInterval(() => void poll(), 3000);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, []);

  const runAction = useCallback(
    async (
      id: string,
      action: () => Promise<OpenCodeRotationStatus>,
    ): Promise<OpenCodeRotationStatus | null> => {
      setBusy(id);
      try {
        const next = await action();
        setStatus(next);
        setError(null);
        return next;
      } catch (actionError) {
        setError(errorText(actionError));
        return null;
      } finally {
        setBusy(null);
      }
    },
    [],
  );

  const saveKey = async (provider: OpenCodeProviderStatus) => {
    const draft = keyDrafts[provider.id] ?? "";
    if (!draft.trim()) return;
    const next = await runAction(`key-save-${provider.id}`, () =>
      opencodeRotationApi.setKey(provider.id, draft),
    );
    if (next) {
      setKeyDrafts((current) => ({ ...current, [provider.id]: "" }));
    }
  };

  return (
    <>
      <AppPageHeader
        icon={<ArrowLeftRight className="h-5 w-5" strokeWidth={1.5} />}
        title={t("nav.apiRotation")}
        actions={
          <Button
            type="button"
            variant="neutral"
            size="compact"
            disabled={busy !== null || loading}
            onClick={() =>
              void runAction("check", opencodeRotationApi.checkNow)
            }
          >
            <RefreshCw className="h-3.5 w-3.5" />
            Check now
          </Button>
        }
      />
      <div
        id="main-content"
        className="min-h-0 flex-1 overflow-y-auto scroll-stable"
      >
        <div className="mx-auto flex max-w-[1240px] flex-col gap-4 px-6 pb-10 pt-4">
          {error ? (
            <div
              role="alert"
              className="rounded-panel border border-danger/40 bg-danger/10 px-4 py-3 text-body text-danger"
            >
              {error}
            </div>
          ) : null}

          {!status && loading ? (
            <div className="flex items-center gap-2 px-1 py-8 text-body text-fg-2">
              <Loader2 className="h-4 w-4 animate-spin" />
              Loading rotation status…
            </div>
          ) : null}

          {status ? (
            <>
              <section className="flex flex-wrap items-center gap-x-5 gap-y-3 rounded-panel border border-border bg-surface px-4 py-3">
                <div className="flex items-center gap-2">
                  <Switch
                    aria-label="Enable API rotation"
                    checked={status.enabled}
                    disabled={busy !== null}
                    onCheckedChange={(enabled) =>
                      void runAction("enabled", () =>
                        opencodeRotationApi.setEnabled(enabled),
                      )
                    }
                  />
                  <span className="text-body font-medium text-fg-1">
                    Enable rotation
                  </span>
                </div>
                <Button
                  type="button"
                  variant="outline"
                  size="compact"
                  disabled={busy !== null || !status.enabled}
                  onClick={() =>
                    void runAction("pause", () =>
                      opencodeRotationApi.setPaused(!status.paused),
                    )
                  }
                >
                  {status.paused ? (
                    <Play className="h-3.5 w-3.5" />
                  ) : (
                    <Pause className="h-3.5 w-3.5" />
                  )}
                  {status.paused ? "Resume" : "Pause"}
                </Button>
                <Badge variant="outline">
                  {summaryStateLabel(status.summaryState)}
                </Badge>
                <Badge
                  variant="outline"
                  className={status.proxyRunning ? "" : "text-danger"}
                >
                  {status.proxyRunning
                    ? "Local proxy running"
                    : "Local proxy stopped"}
                </Badge>
                <span className="text-caption text-fg-2">
                  Next reset:{" "}
                  {status.nextReset
                    ? `${formatReset(status.nextReset)} (${formatTime(status.nextReset)})`
                    : "—"}
                </span>
                <span className="text-caption text-fg-2">
                  Last switch: {formatTime(status.lastSwitchAt)}
                </span>
                <label className="flex items-center gap-2 text-caption text-fg-2">
                  <span>Provider lock</span>
                  <select
                    aria-label="Provider lock"
                    value={status.providerLock ?? "auto"}
                    disabled={busy !== null}
                    onChange={(event) => {
                      const value = event.target.value;
                      void runAction("provider-lock", () =>
                        opencodeRotationApi.setProviderLock(
                          value === "auto"
                            ? null
                            : (value as OpenCodeProviderId),
                        ),
                      );
                    }}
                    className="h-control rounded-control border border-border-strong bg-surface px-2.5 text-body text-fg-1"
                  >
                    <option value="auto">Auto rolling</option>
                    <option value="opencode-go">OpenCode Go only</option>
                    <option value="command-code">Command Code only</option>
                  </select>
                </label>
                {status.providerLock ? (
                  <Badge variant="outline">
                    Locked to{" "}
                    {status.providerLock === "opencode-go"
                      ? "OpenCode Go"
                      : "Command Code"}
                  </Badge>
                ) : null}
                {status.lastError ? (
                  <span className="text-caption text-danger">
                    {status.lastError}
                  </span>
                ) : null}
              </section>

              {!status.proxyRunning ? (
                <div
                  role="status"
                  className="rounded-panel border border-border bg-subtle px-4 py-2.5 text-caption text-fg-1"
                >
                  Local proxy is not running. Start the local proxy in cc-switch
                  before using cc-switch-rolling from OpenCode.
                </div>
              ) : null}

              <div className="grid gap-4 lg:grid-cols-2">
                {status.providers.map((provider) => (
                  <ProviderCard
                    key={provider.id}
                    provider={provider}
                    busy={busy}
                    keyDraft={keyDrafts[provider.id] ?? ""}
                    onKeyDraftChange={(value) =>
                      setKeyDrafts((current) => ({
                        ...current,
                        [provider.id]: value,
                      }))
                    }
                    onSaveKey={() => void saveKey(provider)}
                    onTestKey={() =>
                      void runAction(`key-test-${provider.id}`, () =>
                        opencodeRotationApi.testKey(provider.id),
                      )
                    }
                    onClearKey={() =>
                      void runAction(`key-clear-${provider.id}`, () =>
                        opencodeRotationApi.clearKey(provider.id),
                      )
                    }
                    onFloorChange={(providerId, window, percent) =>
                      void runAction(`floor-${providerId}-${window}`, () =>
                        opencodeRotationApi.setFloor(
                          providerId,
                          window,
                          percent,
                        ),
                      )
                    }
                  />
                ))}
              </div>

              <section className="space-y-3 rounded-panel border border-border bg-surface p-4">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <h2 className="m-0 text-body font-semibold text-fg-1">
                    Model routing
                  </h2>
                </div>
                {status.providerLock ? (
                  <p className="m-0 text-caption text-fg-2">
                    Provider lock is active: only{" "}
                    {status.providerLock === "opencode-go"
                      ? "OpenCode Go"
                      : "Command Code"}{" "}
                    models are routed and synced to OpenCode.
                  </p>
                ) : null}
                <ModelRoutingTable
                  models={status.models}
                  busy={busy}
                  onModeChange={(alias, mode) =>
                    void runAction(`model-${alias}`, () =>
                      opencodeRotationApi.setModelMode(alias, mode),
                    )
                  }
                  onVisibleChange={(alias, visible) =>
                    void runAction(`model-${alias}`, () =>
                      opencodeRotationApi.setModelVisible(alias, visible),
                    )
                  }
                  onVolumeChange={(provider, alias, value) =>
                    void runAction(`volume-${alias}-${provider}`, () =>
                      opencodeRotationApi.setModelVolume(
                        provider,
                        alias,
                        value,
                      ),
                    )
                  }
                  onVolumeReset={(provider, alias) =>
                    void runAction(`volume-${alias}-${provider}`, () =>
                      opencodeRotationApi.resetModelVolume(provider, alias),
                    )
                  }
                  onUpdateModel={(alias, displayName, goModelId, cmdModelId) =>
                    void runAction(`model-${alias}`, () =>
                      opencodeRotationApi.updateModel(
                        alias,
                        displayName,
                        goModelId,
                        cmdModelId,
                      ),
                    )
                  }
                />
              </section>

              <section className="space-y-3 rounded-panel border border-border bg-surface p-4">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <h2 className="m-0 text-body font-semibold text-fg-1">
                    OpenCode provider
                  </h2>
                  <Badge
                    variant="outline"
                    className={
                      status.opencodeSync.lastError ? "text-danger" : ""
                    }
                  >
                    {status.opencodeSync.lastError
                      ? "Sync error"
                      : status.opencodeSync.synced
                        ? "Synced"
                        : status.opencodeSync.removed
                          ? "Removed"
                          : "Not synced"}
                  </Badge>
                </div>
                <div className="grid gap-2 text-caption text-fg-2">
                  <div>
                    Config:{" "}
                    <code className="text-fg-1">
                      {status.opencodeSync.path}
                    </code>
                  </div>
                  <div>
                    Base URL:{" "}
                    <code className="text-fg-1">
                      {status.opencodeSync.proxyBaseUrl}
                    </code>
                  </div>
                  <div>
                    Provider ID:{" "}
                    <code className="text-fg-1">cc-switch-rolling</code>
                  </div>
                  <div>
                    Last sync: {formatTime(status.opencodeSync.lastSyncedAt)}
                  </div>
                  <div>
                    Opening or reloading OpenCode may be required to pick up
                    provider changes.
                  </div>
                  {status.opencodeSync.lastError ? (
                    <div className="text-danger">
                      {status.opencodeSync.lastError}
                    </div>
                  ) : null}
                </div>
                <div className="flex flex-wrap gap-2">
                  <Button
                    type="button"
                    variant="outline"
                    size="compact"
                    disabled={busy !== null}
                    onClick={() =>
                      void runAction("sync", opencodeRotationApi.syncOpenCode)
                    }
                  >
                    Sync to OpenCode
                  </Button>
                  <Button
                    type="button"
                    variant="outline"
                    size="compact"
                    disabled={busy !== null}
                    onClick={() =>
                      void runAction(
                        "remove",
                        opencodeRotationApi.removeOpenCode,
                      )
                    }
                  >
                    Remove from OpenCode
                  </Button>
                </div>
              </section>
            </>
          ) : null}
        </div>
      </div>
    </>
  );
}
