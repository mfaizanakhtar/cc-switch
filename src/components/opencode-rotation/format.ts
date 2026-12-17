import type {
  OpenCodeKeyState,
  OpenCodeModelStatus,
  OpenCodeProviderId,
  OpenCodeProviderState,
  OpenCodeRouteMode,
  OpenCodeSelectionReason,
  OpenCodeSummaryState,
} from "@/types";

export const PROVIDER_LABELS: Record<OpenCodeProviderId, string> = {
  "opencode-go": "OpenCode Go",
  "command-code": "Command Code",
};

export const ROUTE_MODE_LABELS: Record<OpenCodeRouteMode, string> = {
  auto: "Auto",
  "go-first": "Go first",
  "cmd-first": "Command Code first",
  "go-only": "Go only",
  "cmd-only": "Command Code only",
};

const PROVIDER_STATE_LABELS: Record<OpenCodeProviderState, string> = {
  normal: "Normal",
  squeeze: "Squeeze",
  exhausted: "Exhausted",
  cooldown: "Cooldown",
  unavailable: "Unavailable",
  unknown: "Quota unknown",
};

const KEY_STATE_LABELS: Record<OpenCodeKeyState, string> = {
  missing: "Not configured",
  untested: "Configured (not tested)",
  valid: "Valid",
  invalid_auth: "Invalid key",
  no_entitlement: "Subscription/API access required",
  error: "Validation error",
};

const SUMMARY_STATE_LABELS: Record<OpenCodeSummaryState, string> = {
  disabled: "Disabled",
  paused: "Paused",
  active: "Active",
  squeeze: "Squeeze mode",
  exhausted: "Exhausted",
};

const SELECTION_REASON_LABELS: Record<OpenCodeSelectionReason, string> = {
  auto_volume: "published volume",
  tie_headroom: "headroom tie-break",
  tie_priority: "priority tie-break",
  first_choice: "preferred provider",
  fallback: "fallback",
  only_provider: "only provider",
  squeeze: "squeeze",
};

export function providerLabel(provider: OpenCodeProviderId): string {
  return PROVIDER_LABELS[provider];
}

export function providerStateLabel(state: OpenCodeProviderState): string {
  return PROVIDER_STATE_LABELS[state];
}

export function keyStateLabel(
  state: OpenCodeKeyState,
  configured: boolean,
): string {
  if (!configured && state === "missing") return "Not configured";
  return KEY_STATE_LABELS[state];
}

export function summaryStateLabel(state: OpenCodeSummaryState): string {
  return SUMMARY_STATE_LABELS[state];
}

export function selectionReasonLabel(reason: OpenCodeSelectionReason): string {
  return SELECTION_REASON_LABELS[reason];
}

export function formatAutoPreference(model: OpenCodeModelStatus): string {
  if (model.routeOnly) {
    return model.routeOnly === "opencode-go"
      ? "OpenCode Go only"
      : "Command Code only";
  }
  if (model.mode !== "auto") {
    return ROUTE_MODE_LABELS[model.mode];
  }
  const valid = (value: number | undefined): value is number =>
    typeof value === "number" && Number.isFinite(value) && value >= 0;
  const go = valid(model.goMonthlyUsd);
  const cmd = valid(model.cmdMonthlyUsd);
  if (go && cmd) {
    const goVolume = model.goMonthlyUsd as number;
    const cmdVolume = model.cmdMonthlyUsd as number;
    if (Math.abs(goVolume - cmdVolume) < 1e-9) {
      return "Tie → headroom";
    }
    if (goVolume > cmdVolume) {
      return cmdVolume > 0
        ? `Go ${(goVolume / cmdVolume).toFixed(1)}× volume`
        : "Go volume higher";
    }
    return goVolume > 0
      ? `Command Code ${(cmdVolume / goVolume).toFixed(1)}× volume`
      : "Command Code volume higher";
  }
  if (go) return "Go volume known";
  if (cmd) return "Command Code volume known";
  return "Tie → priority";
}

export function lastRouteLabel(
  lastRoute: OpenCodeModelStatus["lastRoute"],
): string {
  if (!lastRoute) return "—";
  const squeeze = lastRoute.isSqueeze ? "squeeze · " : "";
  return `${providerLabel(lastRoute.provider)} · ${squeeze}${selectionReasonLabel(lastRoute.reason)}`;
}

export function formatTime(ms: number | null | undefined): string {
  if (!ms) return "—";
  return new Date(ms).toLocaleString();
}

export function formatReset(
  ms: number | null | undefined,
  now = Date.now(),
): string {
  if (!ms) return "—";
  const diff = ms - now;
  if (diff <= 0) return "Resetting now";
  const totalMinutes = Math.ceil(diff / 60_000);
  if (totalMinutes < 60) return `${totalMinutes}m`;
  const hours = Math.floor(totalMinutes / 60);
  const minutes = totalMinutes % 60;
  if (hours < 24) return `${hours}h ${minutes}m`;
  const days = Math.floor(hours / 24);
  return `${days}d ${hours % 24}h`;
}

export function formatRemaining(remainingPercent: number | undefined): string {
  if (
    typeof remainingPercent !== "number" ||
    !Number.isFinite(remainingPercent)
  ) {
    return "Unknown";
  }
  return `${Math.round(remainingPercent)}% remaining`;
}
