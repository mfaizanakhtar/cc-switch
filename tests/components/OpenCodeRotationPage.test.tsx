import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { OpenCodeRotationPage } from "@/components/opencode-rotation/OpenCodeRotationPage";
import { formatAutoPreference } from "@/components/opencode-rotation/format";
import type { OpenCodeModelStatus, OpenCodeRotationStatus } from "@/types";

vi.mock("react-i18next", () => ({
  useTranslation: () => ({
    t: (key: string) => key,
  }),
}));

const api = vi.hoisted(() => ({
  status: vi.fn(),
  setEnabled: vi.fn(),
  setPaused: vi.fn(),
  checkNow: vi.fn(),
  setKey: vi.fn(),
  clearKey: vi.fn(),
  testKey: vi.fn(),
  setFloor: vi.fn(),
  setProviderOrder: vi.fn(),
  setModelMode: vi.fn(),
  setModelVisible: vi.fn(),
  setModelVolume: vi.fn(),
  resetModelVolume: vi.fn(),
  updateModel: vi.fn(),
  syncOpenCode: vi.fn(),
  removeOpenCode: vi.fn(),
}));

vi.mock("@/lib/api", () => ({
  opencodeRotationApi: api,
}));

const FUTURE = 4_102_444_800_000;

function makeModel(
  overrides: Partial<OpenCodeModelStatus>,
): OpenCodeModelStatus {
  return {
    alias: "glm-5.3",
    displayName: "GLM-5.3",
    goModelId: "glm-5.3",
    cmdModelId: "zai-org/GLM-5.3",
    goMonthlyUsd: 200,
    cmdMonthlyUsd: 60,
    mode: "auto",
    visible: true,
    builtin: true,
    lastRoute: {
      provider: "opencode-go",
      reason: "auto_volume",
      isSqueeze: false,
      at: 1_700_000_000_000,
    },
    ...overrides,
  };
}

function makeStatus(
  overrides: Partial<OpenCodeRotationStatus> = {},
): OpenCodeRotationStatus {
  return {
    enabled: true,
    paused: false,
    proxyRunning: true,
    pollSeconds: 60,
    providerOrder: ["opencode-go", "command-code"],
    providers: [
      {
        id: "opencode-go",
        label: "OpenCode Go",
        keyConfigured: true,
        keyState: "valid",
        floors: { fiveHour: 5, weekly: 5, monthly: 5 },
        quota: {
          fiveHour: {
            usedPercent: 28,
            remainingPercent: 72,
            resetsAt: FUTURE,
            exhausted: false,
          },
          weekly: {
            usedPercent: 40,
            remainingPercent: 60,
            resetsAt: FUTURE,
            exhausted: false,
          },
          monthly: {
            usedPercent: 20,
            remainingPercent: 80,
            resetsAt: FUTURE,
            exhausted: false,
          },
          polledAt: 1_700_000_000_000,
          lastSuccessAt: 1_700_000_000_000,
          stale: false,
        },
        normalEligible: true,
        squeezeEligible: true,
        normalHeadroom: 55,
        squeezeHeadroom: 60,
        state: "normal",
        priority: 1,
      },
      {
        id: "command-code",
        label: "Command Code",
        keyConfigured: false,
        keyState: "missing",
        floors: { fiveHour: 5, weekly: 5, monthly: 5 },
        quota: { stale: false },
        normalEligible: false,
        squeezeEligible: false,
        state: "unavailable",
        priority: 2,
      },
    ],
    models: [
      makeModel({}),
      makeModel({
        alias: "glm-5.3-flash",
        displayName: "GLM-5.3-Flash",
        goModelId: "glm-5.3-flash",
        cmdModelId: "z-ai/glm-5.3-flash",
        goMonthlyUsd: 60,
        cmdMonthlyUsd: 100,
        lastRoute: undefined,
      }),
      makeModel({
        alias: "glm-5.2-cmd",
        displayName: "GLM-5.2 (Command Code only)",
        goModelId: undefined,
        cmdModelId: "zai-org/GLM-5.2",
        goMonthlyUsd: undefined,
        cmdMonthlyUsd: 70,
        mode: "cmd-only",
        routeOnly: "command-code",
        lastRoute: undefined,
      }),
      makeModel({
        alias: "longcat-2.5-go",
        displayName: "LongCat-2.5 (OpenCode Go only)",
        goModelId: "longcat-2.5",
        cmdModelId: undefined,
        goMonthlyUsd: 60,
        cmdMonthlyUsd: undefined,
        mode: "go-only",
        routeOnly: "opencode-go",
        lastRoute: undefined,
      }),
    ],
    opencodeSync: {
      synced: true,
      removed: false,
      path: "/home/ai/.config/opencode/opencode.json",
      proxyBaseUrl: "http://127.0.0.1:15721/rolling/v1",
      lastSyncedAt: 1_700_000_000_000,
    },
    lastDecisionAt: 1_700_000_000_000,
    lastSwitchAt: 1_700_000_000_000,
    summaryState: "active",
    nextReset: FUTURE,
    ...overrides,
  };
}

beforeEach(() => {
  Object.values(api).forEach((mock) => mock.mockReset());
});

afterEach(() => {
  cleanup();
});

describe("OpenCodeRotationPage", () => {
  it("renders provider meters and the model catalog with automatic preferences", async () => {
    const status = makeStatus();
    api.status.mockResolvedValue(status);
    render(<OpenCodeRotationPage />);

    const goCard = await screen.findByTestId("provider-card-opencode-go");
    expect(within(goCard).getByText("OpenCode Go")).toBeInTheDocument();
    expect(within(goCard).getAllByText("72% remaining").length).toBeGreaterThan(
      0,
    );
    expect(within(goCard).getByText(/Valid/)).toBeInTheDocument();

    expect(screen.getByText("GLM-5.3")).toBeInTheDocument();
    expect(screen.getByText("Go 3.3× volume")).toBeInTheDocument();
    expect(screen.getByText("Command Code 1.7× volume")).toBeInTheDocument();
    const routeOnlyMode = screen.getByLabelText("Mode for glm-5.2-cmd");
    expect(routeOnlyMode).toHaveValue("cmd-only");
    expect(routeOnlyMode).toBeDisabled();
    expect(screen.getByText("GLM-5.2 (Command Code only)")).toBeInTheDocument();
    expect(
      screen.getByText("LongCat-2.5 (OpenCode Go only)"),
    ).toBeInTheDocument();
  });

  it("keeps the key input write-only and clears it after saving", async () => {
    const status = makeStatus();
    api.status.mockResolvedValue(status);
    api.setKey.mockResolvedValue(status);
    render(<OpenCodeRotationPage />);
    const card = await screen.findByTestId("provider-card-opencode-go");
    const input = within(card).getByLabelText("OpenCode Go API key");
    expect(input).toHaveAttribute("type", "password");
    fireEvent.change(input, { target: { value: "sk-new-secret-value" } });
    fireEvent.click(within(card).getByRole("button", { name: "Save & test" }));
    await waitFor(() =>
      expect(api.setKey).toHaveBeenCalledWith(
        "opencode-go",
        "sk-new-secret-value",
      ),
    );
    await waitFor(() =>
      expect(within(card).getByLabelText("OpenCode Go API key")).toHaveValue(
        "",
      ),
    );
    expect(screen.queryByText("sk-new-secret-value")).not.toBeInTheDocument();
  });

  it("wires enable, pause, check now, and OpenCode sync controls", async () => {
    const status = makeStatus();
    api.status.mockResolvedValue(status);
    api.setEnabled.mockResolvedValue({ ...status, enabled: false });
    api.setPaused.mockResolvedValue({ ...status, paused: true });
    api.checkNow.mockResolvedValue(status);
    api.syncOpenCode.mockResolvedValue(status);
    api.removeOpenCode.mockResolvedValue({
      ...status,
      opencodeSync: { ...status.opencodeSync, synced: false, removed: true },
    });
    render(<OpenCodeRotationPage />);

    await screen.findByTestId("provider-card-opencode-go");
    fireEvent.click(screen.getByRole("button", { name: /Check now/ }));
    await waitFor(() => expect(api.checkNow).toHaveBeenCalledTimes(1));

    fireEvent.click(screen.getByRole("button", { name: /Pause/ }));
    await waitFor(() => expect(api.setPaused).toHaveBeenCalledWith(true));

    fireEvent.click(
      screen.getByRole("switch", { name: "Enable API rotation" }),
    );
    await waitFor(() => expect(api.setEnabled).toHaveBeenCalledWith(false));

    fireEvent.click(screen.getByRole("button", { name: "Sync to OpenCode" }));
    await waitFor(() => expect(api.syncOpenCode).toHaveBeenCalledTimes(1));

    fireEvent.click(
      screen.getByRole("button", { name: "Remove from OpenCode" }),
    );
    await waitFor(() => expect(api.removeOpenCode).toHaveBeenCalledTimes(1));
  });

  it("filters/search models and calls mode, visibility, and volume actions", async () => {
    const status = makeStatus();
    api.status.mockResolvedValue(status);
    api.setModelMode.mockResolvedValue(status);
    api.setModelVisible.mockResolvedValue(status);
    api.setModelVolume.mockResolvedValue(status);
    render(<OpenCodeRotationPage />);

    await screen.findByTestId("provider-card-opencode-go");
    fireEvent.change(screen.getByLabelText("Model filter"), {
      target: { value: "cmd-only" },
    });
    expect(screen.getByText("glm-5.2-cmd")).toBeInTheDocument();
    expect(screen.queryByText("glm-5.3")).not.toBeInTheDocument();

    fireEvent.change(screen.getByLabelText("Model filter"), {
      target: { value: "all" },
    });
    fireEvent.change(screen.getByLabelText("Mode for glm-5.3"), {
      target: { value: "go-first" },
    });
    await waitFor(() =>
      expect(api.setModelMode).toHaveBeenCalledWith("glm-5.3", "go-first"),
    );

    fireEvent.click(screen.getByLabelText("Visible in OpenCode for glm-5.3"));
    await waitFor(() =>
      expect(api.setModelVisible).toHaveBeenCalledWith("glm-5.3", false),
    );

    const volumeInput = screen.getByLabelText(
      "glm-5.3 OpenCode Go monthly volume",
    );
    fireEvent.change(volumeInput, { target: { value: "250" } });
    fireEvent.blur(volumeInput);
    await waitFor(() =>
      expect(api.setModelVolume).toHaveBeenCalledWith(
        "opencode-go",
        "glm-5.3",
        250,
      ),
    );

    fireEvent.change(screen.getByLabelText("Search models"), {
      target: { value: "flash" },
    });
    expect(screen.getAllByText("glm-5.3-flash").length).toBeGreaterThan(0);
    expect(screen.queryByText("glm-5.2-cmd")).not.toBeInTheDocument();
  });

  it("shows proxy warning and sync errors", async () => {
    api.status.mockResolvedValue(
      makeStatus({
        proxyRunning: false,
        opencodeSync: {
          synced: false,
          removed: false,
          path: "/home/ai/.config/opencode/opencode.json",
          proxyBaseUrl: "http://127.0.0.1:15721/rolling/v1",
          lastError: "disk denied",
        },
      }),
    );
    render(<OpenCodeRotationPage />);
    expect(
      await screen.findByText(/Local proxy is not running/),
    ).toBeInTheDocument();
    expect(screen.getByText("disk denied")).toBeInTheDocument();
    expect(screen.getByText("Sync error")).toBeInTheDocument();
  });

  it("formats auto preference labels", () => {
    expect(formatAutoPreference(makeModel({}))).toBe("Go 3.3× volume");
    expect(
      formatAutoPreference(
        makeModel({
          goMonthlyUsd: 60,
          cmdMonthlyUsd: 100,
        }),
      ),
    ).toBe("Command Code 1.7× volume");
    expect(
      formatAutoPreference(
        makeModel({
          goMonthlyUsd: 100,
          cmdMonthlyUsd: 100,
        }),
      ),
    ).toBe("Tie → headroom");
    expect(
      formatAutoPreference(
        makeModel({
          goModelId: undefined,
          goMonthlyUsd: undefined,
          mode: "cmd-only",
          routeOnly: "command-code",
        }),
      ),
    ).toBe("Command Code only");
    expect(formatAutoPreference(makeModel({ mode: "go-first" }))).toBe(
      "Go first",
    );
  });
});
