import { invoke } from "@tauri-apps/api/core";
import type {
  OpenCodeProviderId,
  OpenCodeRouteMode,
  OpenCodeRotationStatus,
} from "@/types";

export const opencodeRotationApi = {
  status: (): Promise<OpenCodeRotationStatus> =>
    invoke("get_opencode_rotation_status"),
  setEnabled: (enabled: boolean): Promise<OpenCodeRotationStatus> =>
    invoke("opencode_rotation_set_enabled", { enabled }),
  setPaused: (paused: boolean): Promise<OpenCodeRotationStatus> =>
    invoke("opencode_rotation_set_paused", { paused }),
  checkNow: (): Promise<OpenCodeRotationStatus> =>
    invoke("opencode_rotation_check_now"),
  setKey: (
    provider: OpenCodeProviderId,
    apiKey: string,
  ): Promise<OpenCodeRotationStatus> =>
    invoke("opencode_rotation_set_key", { provider, apiKey }),
  clearKey: (provider: OpenCodeProviderId): Promise<OpenCodeRotationStatus> =>
    invoke("opencode_rotation_clear_key", { provider }),
  testKey: (provider: OpenCodeProviderId): Promise<OpenCodeRotationStatus> =>
    invoke("opencode_rotation_test_key", { provider }),
  setFloor: (
    provider: OpenCodeProviderId,
    window: "five-hour" | "weekly" | "monthly",
    percent: number,
  ): Promise<OpenCodeRotationStatus> =>
    invoke("opencode_rotation_set_floor", { provider, window, percent }),
  setProviderOrder: (
    order: OpenCodeProviderId[],
  ): Promise<OpenCodeRotationStatus> =>
    invoke("opencode_rotation_set_provider_order", { order }),
  setProviderLock: (
    providerLock: OpenCodeProviderId | null,
  ): Promise<OpenCodeRotationStatus> =>
    invoke("opencode_rotation_set_provider_lock", { providerLock }),
  setModelMode: (
    alias: string,
    mode: OpenCodeRouteMode,
  ): Promise<OpenCodeRotationStatus> =>
    invoke("opencode_rotation_set_model_mode", { alias, mode }),
  setModelVisible: (
    alias: string,
    visible: boolean,
  ): Promise<OpenCodeRotationStatus> =>
    invoke("opencode_rotation_set_model_visible", { alias, visible }),
  setModelVolume: (
    provider: OpenCodeProviderId,
    alias: string,
    monthlyUsd: number | null,
  ): Promise<OpenCodeRotationStatus> =>
    invoke("opencode_rotation_set_model_volume", {
      provider,
      alias,
      monthlyUsd,
    }),
  resetModelVolume: (
    provider: OpenCodeProviderId,
    alias: string,
  ): Promise<OpenCodeRotationStatus> =>
    invoke("opencode_rotation_reset_model_volume", { provider, alias }),
  updateModel: (
    alias: string,
    displayName: string,
    goModelId: string | null,
    cmdModelId: string | null,
  ): Promise<OpenCodeRotationStatus> =>
    invoke("opencode_rotation_update_model", {
      alias,
      displayName,
      goModelId,
      cmdModelId,
    }),
  syncOpenCode: (): Promise<OpenCodeRotationStatus> =>
    invoke("opencode_rotation_sync_opencode"),
  removeOpenCode: (): Promise<OpenCodeRotationStatus> =>
    invoke("opencode_rotation_remove_opencode"),
};
