import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { FormEvent } from "react";
import { ArrowClockwiseRegular, CopyRegular } from "@fluentui/react-icons";
import { ApiError, type ViewerApi } from "../api";
import ui from "../styles/primitives.module.css";
import type {
  AuthLoginScope,
  AuthStatus,
  DevBoxListRequest,
  DevBoxSummary,
  DevCenterAuthStatus,
  OpenSessionRequest,
} from "../types";
import styles from "./ConnectionDialog.module.css";

interface DevBoxConnectionProps {
  api: ViewerApi | undefined;
  busy: boolean;
  onConnect: (request: OpenSessionRequest) => Promise<void>;
  onError: (message: string) => void;
}

function upnStorageKey(tenantId: string | null | undefined): string {
  return `rdp-use.remembered-upn.${tenantId || "default"}`;
}

const LAST_TENANT_STORAGE_KEY = "rdp-use.last-tenant";

function readRememberedUpn(tenantId: string | null | undefined): string {
  try {
    return window.localStorage.getItem(upnStorageKey(tenantId)) ?? "";
  } catch {
    return "";
  }
}

function readLastTenant(): string {
  try {
    return window.localStorage.getItem(LAST_TENANT_STORAGE_KEY) ?? "";
  } catch {
    return "";
  }
}

function formatPowerState(state: string | null | undefined): string {
  const normalized = (state ?? "").trim();
  return normalized || "Unknown";
}

function isRunning(box: DevBoxSummary): boolean {
  return (box.powerState ?? "").toLowerCase() === "running";
}

function isStartable(box: DevBoxSummary): boolean {
  const state = (box.powerState ?? "").toLowerCase();
  return state === "stopped" || state === "hibernated" || state === "deallocated";
}

function isStarting(box: DevBoxSummary): boolean {
  return (box.powerState ?? "").toLowerCase() === "starting";
}

function isDevCenterAuthRequired(error: unknown): boolean {
  return error instanceof ApiError && error.detail?.code === "DEVCENTER_AUTH_REQUIRED";
}

function isDevCenterVaultError(error: unknown): error is ApiError {
  return error instanceof ApiError && (error.status === 500 || error.detail?.code === "DEVCENTER_VAULT_ERROR");
}

function shellArgument(value: string): string {
  return /^[\w.@-]+$/.test(value) ? value : `'${value.replace(/'/g, "'\\''")}'`;
}

function CopyableCommand({ command }: { command: string }) {
  const [copyLabel, setCopyLabel] = useState("Copy");

  useEffect(() => {
    if (copyLabel === "Copy") return;
    const timer = window.setTimeout(() => setCopyLabel("Copy"), 1800);
    return () => window.clearTimeout(timer);
  }, [copyLabel]);

  async function copyCommand() {
    try {
      await navigator.clipboard.writeText(command);
      setCopyLabel("Copied");
    } catch {
      setCopyLabel("Copy failed");
    }
  }

  return (
    <div className={styles.cmdRow}>
      <code className={`${styles.cmdText} ${ui.mono}`}>{command}</code>
      <button type="button" onClick={copyCommand} title="Copy login command">
        <CopyRegular fontSize={13} />
        {copyLabel}
      </button>
    </div>
  );
}

export function DevBoxConnection({ api, busy, onConnect, onError }: DevBoxConnectionProps) {
  const [auth, setAuth] = useState<AuthStatus | null>(null);
  const [authLoading, setAuthLoading] = useState(false);
  const [authError, setAuthError] = useState("");
  const [signingInScope, setSigningInScope] = useState<AuthLoginScope | null>(null);
  const [tenantInput, setTenantInput] = useState(readLastTenant);

  const [upn, setUpn] = useState("");
  const [rememberUpn, setRememberUpn] = useState(false);

  const [boxes, setBoxes] = useState<DevBoxSummary[]>([]);
  const [boxesLoading, setBoxesLoading] = useState(false);
  const [boxesError, setBoxesError] = useState<"auth-required" | "unavailable" | null>(null);
  const [devCenterAuth, setDevCenterAuth] = useState<DevCenterAuthStatus | null>(null);
  const [devCenterVaultError, setDevCenterVaultError] = useState<string | null>(null);
  const [startingKeys, setStartingKeys] = useState<Record<string, boolean>>({});
  const [projectFilter, setProjectFilter] = useState("");

  const [manualOpen, setManualOpen] = useState(false);
  const [manualTarget, setManualTarget] = useState("");

  const pollTimersRef = useRef<number[]>([]);

  const clearPolls = useCallback(() => {
    for (const id of pollTimersRef.current) window.clearTimeout(id);
    pollTimersRef.current = [];
  }, []);

  useEffect(() => clearPolls, [clearPolls]);

  const loadAuth = useCallback(async (signal?: AbortSignal) => {
    if (!api) return;
    setAuthLoading(true);
    setAuthError("");
    try {
      const status = await api.authStatus(signal);
      if (signal?.aborted) return;
      setAuth(status);
      if (status.tenantId) {
        setTenantInput((prev) => prev || status.tenantId || "");
      }
      const saved = readRememberedUpn(status.tenantId);
      if (saved) {
        setUpn((prev) => prev || saved);
        setRememberUpn(true);
      }
    } catch (error) {
      if (signal?.aborted) return;
      setAuthError(error instanceof Error ? error.message : "Could not check host RDP sign-in.");
    } finally {
      if (!signal?.aborted) setAuthLoading(false);
    }
  }, [api]);

  const showDevBoxSignIn = useCallback(() => {
    setBoxesError("auth-required");
    setManualOpen(true);
  }, []);

  const loadBoxes = useCallback(async (filter: DevBoxListRequest = {}, signal?: AbortSignal) => {
    if (!api) return;
    setBoxesLoading(true);
    try {
      const devAuth = await api.devBoxAuthStatus(signal);
      if (signal?.aborted) return;
      setDevCenterAuth(devAuth);
      if (devAuth.tenantId) {
        setTenantInput((prev) => prev || devAuth.tenantId || "");
      }
      if (!devAuth.hasRefreshToken) {
        setDevCenterVaultError(null);
        showDevBoxSignIn();
        return;
      }

      const { boxes: discovered } = await api.listDevBoxes(filter, signal);
      if (signal?.aborted) return;
      setDevCenterVaultError(null);
      setBoxesError(null);
      setBoxes(discovered);
      setProjectFilter((current) =>
        current && !discovered.some((box) => box.projectName === current) ? "" : current,
      );
      if (discovered.length === 0) setManualOpen(true);
    } catch (error) {
      if (signal?.aborted) return;
      const vaultError = isDevCenterVaultError(error) ? error.message : null;
      setDevCenterVaultError(vaultError);
      if (vaultError !== null) {
        setBoxesError(null);
        setManualOpen(true);
      } else if (isDevCenterAuthRequired(error)) {
        showDevBoxSignIn();
      } else {
        setBoxesError("unavailable");
        setManualOpen(true);
      }
    } finally {
      if (!signal?.aborted) setBoxesLoading(false);
    }
  }, [api, showDevBoxSignIn]);

  useEffect(() => {
    if (!api) return;
    const controller = new AbortController();
    void loadAuth(controller.signal);
    void loadBoxes({}, controller.signal);
    return () => controller.abort();
  }, [api, loadAuth, loadBoxes]);

  const duplicateNames = useMemo(() => {
    const counts = new Map<string, number>();
    for (const box of boxes) {
      const key = box.name.toLowerCase();
      counts.set(key, (counts.get(key) ?? 0) + 1);
    }
    return new Set([...counts.entries()].filter(([, n]) => n > 1).map(([k]) => k));
  }, [boxes]);

  const projects = useMemo(
    () => [...new Set(boxes.map((b) => b.projectName))].sort(),
    [boxes],
  );

  const visibleBoxes = useMemo(
    () => (projectFilter ? boxes.filter((b) => b.projectName === projectFilter) : boxes),
    [boxes, projectFilter],
  );

  function handleRememberChange(checked: boolean) {
    setRememberUpn(checked);
    const key = upnStorageKey(auth?.tenantId);
    try {
      if (!checked) {
        window.localStorage.removeItem(key);
      } else if (upn.trim()) {
        window.localStorage.setItem(key, upn.trim());
      }
    } catch {
      // Ignore storage errors.
    }
  }

  function persistUpnIfOptedIn(value: string) {
    if (!rememberUpn) return;
    try {
      window.localStorage.setItem(upnStorageKey(auth?.tenantId), value);
    } catch {
      // Ignore storage errors.
    }
  }

  async function connectTarget(targetId: string) {
    const trimmedUpn = upn.trim();
    if (!trimmedUpn) {
      onError("Enter your Windows account (UPN) before connecting.");
      return;
    }
    if (!auth?.hasRefreshToken) {
      onError("Host RDP sign-in is required before connecting to an AVD Dev Box.");
      return;
    }
    onError("");
    await onConnect({ targetId, user: trimmedUpn });
    persistUpnIfOptedIn(trimmedUpn);
  }

  async function handleStartBox(box: DevBoxSummary) {
    if (!api) return;
    const rowKey = `${box.devCenterUri}:${box.projectName}:${box.name}`;
    setStartingKeys((prev) => ({ ...prev, [rowKey]: true }));
    onError("");
    try {
      await api.powerDevBox({
        devCenterUri: box.devCenterUri,
        projectName: box.projectName,
        name: box.name,
        action: "start",
      });
      let attempts = 0;
      const poll = () => {
        attempts += 1;
        const id = window.setTimeout(async () => {
          try {
            const { boxes: updated } = await api.listDevBoxes({
              devCenterUri: box.devCenterUri,
              projectName: box.projectName,
            });
            const match = updated.find((b) => b.name === box.name);
            if (match) {
              setBoxes((prev) =>
                prev.map((entry) =>
                  entry.devCenterUri === box.devCenterUri &&
                  entry.projectName === box.projectName &&
                  entry.name === box.name
                    ? match
                    : entry,
                ),
              );
              if (isRunning(match)) {
                setStartingKeys((prev) => ({ ...prev, [rowKey]: false }));
                return;
              }
            }
          } catch (error) {
            const vaultError = isDevCenterVaultError(error) ? error.message : null;
            if (vaultError !== null || isDevCenterAuthRequired(error)) {
              if (vaultError !== null) {
                setDevCenterVaultError(vaultError);
                setManualOpen(true);
              } else {
                showDevBoxSignIn();
              }
              setStartingKeys((prev) => ({ ...prev, [rowKey]: false }));
              return;
            }
          }
          if (attempts < 24) {
            poll();
          } else {
            setStartingKeys((prev) => ({ ...prev, [rowKey]: false }));
          }
        }, 5000);
        pollTimersRef.current.push(id);
      };
      poll();
    } catch (error) {
      setStartingKeys((prev) => ({ ...prev, [rowKey]: false }));
      if (isDevCenterAuthRequired(error)) {
        showDevBoxSignIn();
      } else {
        onError(error instanceof Error ? error.message : `Could not start ${box.name}.`);
      }
    }
  }

  async function startInteractiveLogin(scope: AuthLoginScope) {
    if (!api) return;
    const preferredTenant =
      tenantInput.trim() ||
      (scope === "devcenter"
        ? (devCenterAuth?.tenantId ?? auth?.tenantId ?? "")
        : (auth?.tenantId ?? devCenterAuth?.tenantId ?? ""));
    if (!preferredTenant) {
      onError("Enter your Entra Tenant ID (or domain, e.g. contoso.onmicrosoft.com) before signing in.");
      return;
    }
    try {
      window.localStorage.setItem(LAST_TENANT_STORAGE_KEY, preferredTenant);
    } catch {
      // Ignore storage errors.
    }
    onError("");
    setSigningInScope(scope);
    try {
      const hint = upn.trim();
      const result = await api.authLogin({
        scope,
        tenantId: preferredTenant,
        ...(hint ? { loginHint: hint } : {}),
      });
      if (result.rdp) setAuth(result.rdp);
      if (result.devCenter) {
        setDevCenterAuth(result.devCenter);
        setDevCenterVaultError(null);
        await loadBoxes({ refresh: true });
      }
    } catch (error) {
      onError(error instanceof Error ? error.message : "Interactive sign-in failed.");
    } finally {
      setSigningInScope(null);
    }
  }

  function handleManualSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const raw = manualTarget.trim();
    if (!raw) {
      onError("Enter a Dev Box name or avd-devbox:// URI.");
      return;
    }
    const targetId = raw.includes("://") ? raw : `avd-devbox://${raw}`;
    void connectTarget(targetId);
  }

  const tenantId = auth?.tenantId ?? devCenterAuth?.tenantId;
  const effectiveTenant = tenantInput.trim() || tenantId || "";
  const trimmedUpn = upn.trim();
  const loginHint = trimmedUpn ? ` --login-hint ${shellArgument(trimmedUpn)}` : "";
  const loginCommand = `rdp-use auth login --tenant ${effectiveTenant ? shellArgument(effectiveTenant) : "<TENANT_ID>"}${loginHint}`;
  const devBoxSignInRequired = devCenterVaultError === null && boxesError === "auth-required";
  const rdpSignedIn = Boolean(auth?.hasRefreshToken);
  const devCenterSignedIn = Boolean(devCenterAuth?.hasRefreshToken) && !devBoxSignInRequired;
  const fullySignedIn = rdpSignedIn && devCenterSignedIn;
  const needsAnySignIn = !fullySignedIn;
  const loginBusy = signingInScope !== null;
  const canConnect = Boolean(rdpSignedIn && trimmedUpn && !busy && !loginBusy);
  const signedInAt = auth?.issuedAt ?? devCenterAuth?.issuedAt ?? auth?.lastRefreshedAt ?? null;

  return (
    <div className={styles.tabBody}>
      <div
        className={styles.banner}
        data-tone={
          authError || needsAnySignIn
            ? "warn"
            : auth?.phishingResistant
              ? "ok"
              : "neutral"
        }
      >
        <div className={styles.bannerMain}>
          <span className={`${ui.statusDot} ${styles.bannerDot}`} aria-hidden="true" />
          <div className={styles.bannerText}>
            {authLoading && !auth ? (
              <span>Checking Entra sign-in…</span>
            ) : authError ? (
              <span>{authError}</span>
            ) : fullySignedIn ? (
              <>
                <strong>
                  {auth?.phishingResistant
                    ? "Signed in · FIDO2 (RDP + Dev Center)"
                    : "Signed in · RDP + Dev Center"}
                </strong>
                <span className={`${ui.muted} ${ui.mono}`}>
                  {tenantId ? `tenant ${tenantId.slice(0, 8)}…` : "signed in"}
                  {signedInAt
                    ? ` · signed in ${new Date(signedInAt).toLocaleTimeString()}`
                    : ""}
                </span>
              </>
            ) : (
              <>
                <strong>Sign in with FIDO2</strong>
                <span className={ui.muted}>
                  {rdpSignedIn || devCenterSignedIn
                    ? "One sign-in refreshes both Dev Box discovery and RDP together (single YubiKey touch)."
                    : "Single YubiKey touch unlocks both Dev Box discovery and RDP connections (zero external browser)."}
                </span>
                <details className={styles.cliFallback}>
                  <summary className={styles.cliSummary}>Headless / CLI command</summary>
                  <CopyableCommand key={loginCommand} command={loginCommand} />
                </details>
              </>
            )}
          </div>
        </div>
        <div className={styles.bannerActions}>
          {needsAnySignIn ? (
            <button
              type="button"
              className={ui.primaryButton}
              onClick={() => void startInteractiveLogin("all")}
              disabled={loginBusy || busy || !api}
            >
              {loginBusy ? "Signing in…" : "Sign in with FIDO2"}
            </button>
          ) : (
            <button
              type="button"
              onClick={() => void startInteractiveLogin("all")}
              disabled={loginBusy || busy || !api}
              title="Refresh both RDP and Dev Center credentials with one FIDO2 sign-in"
            >
              {loginBusy ? "Signing in…" : "Re-sign in"}
            </button>
          )}
          <button
            type="button"
            className={ui.quietButton}
            onClick={() => {
              void loadAuth();
              void loadBoxes({ refresh: true });
            }}
            disabled={authLoading || boxesLoading || loginBusy || !api}
            title="Re-check sign-in status"
          >
            Check again
          </button>
        </div>
      </div>

      {needsAnySignIn && (
        <div className={styles.field}>
          <label className={styles.fieldLabel} htmlFor="avd-tenant">
            Entra Tenant ID or domain
          </label>
          <input
            id="avd-tenant"
            className={ui.mono}
            placeholder="00000000-0000-0000-0000-000000000000 or contoso.onmicrosoft.com"
            value={tenantInput}
            onChange={(e) => setTenantInput(e.target.value)}
            disabled={loginBusy}
          />
        </div>
      )}

      <div className={styles.field}>
        <label className={styles.fieldLabel} htmlFor="avd-upn">
          Windows account (UPN)
        </label>
        <input
          id="avd-upn"
          type="email"
          autoComplete="username"
          placeholder="operator@example.com"
          value={upn}
          onChange={(e) => setUpn(e.target.value)}
        />
        <label className={styles.checkbox}>
          <input
            type="checkbox"
            checked={rememberUpn}
            onChange={(e) => handleRememberChange(e.target.checked)}
          />
          Remember account on this device
        </label>
      </div>

      <div className={styles.section}>
        <div className={styles.sectionHead}>
          <span className={ui.sectionLabel}>Your Dev Boxes</span>
          {!devBoxSignInRequired && (
            <div className={styles.sectionTools}>
              {devCenterVaultError === null && projects.length > 1 && (
                <select
                  aria-label="Filter by project"
                  value={projectFilter}
                  onChange={(e) => setProjectFilter(e.target.value)}
                >
                  <option value="">All projects ({boxes.length})</option>
                  {projects.map((p) => (
                    <option key={p} value={p}>{p}</option>
                  ))}
                </select>
              )}
              <button
                type="button"
                className={ui.quietButton}
                onClick={() => void loadBoxes({ refresh: true })}
                disabled={boxesLoading || !api}
              >
                <ArrowClockwiseRegular fontSize={14} />
                Refresh
              </button>
            </div>
          )}
        </div>

        {devCenterVaultError !== null ? (
          <div className={styles.banner} data-tone="warn" role="alert">
            <div className={styles.bannerMain}>
              <span className={`${ui.statusDot} ${styles.bannerDot}`} aria-hidden="true" />
              <div className={styles.bannerText}>
                <strong>Dev Center credential storage error</strong>
                <span className={ui.muted}>{devCenterVaultError}</span>
              </div>
            </div>
          </div>
        ) : devBoxSignInRequired ? (
          <p className={ui.emptyState}>
            Click <strong>Sign in with FIDO2</strong> above to discover your Azure Dev Boxes, or enter a target manually below.
          </p>
        ) : boxesLoading && boxes.length === 0 ? (
          <p className={ui.emptyState}>Discovering Dev Boxes across your Azure subscriptions…</p>
        ) : boxesError ? (
          <p className={ui.notice} data-tone="warn" role="status">
            Dev Box discovery is unavailable. Try refreshing or enter a target manually.
          </p>
        ) : visibleBoxes.length === 0 ? (
          <p className={ui.emptyState}>No Dev Boxes found. Use manual target entry below if needed.</p>
        ) : (
          <ul className={styles.devboxList} aria-label="Discovered Dev Boxes">
            {visibleBoxes.map((box) => {
              const rowKey = `${box.devCenterUri}:${box.projectName}:${box.name}`;
              const starting = Boolean(startingKeys[rowKey]) || isStarting(box);
              const running = isRunning(box);
              const startable = isStartable(box);
              const isDup = duplicateNames.has(box.name.toLowerCase());
              const subtitle = [box.projectName, box.poolName, box.osType]
                .filter(Boolean)
                .join(" · ");
              return (
                <li key={rowKey} className={styles.devboxRow}>
                  <div className={styles.devboxMeta}>
                    <span className={`${styles.devboxName} ${ui.mono}`}>{box.name}</span>
                    <span className={styles.devboxSub}>{subtitle}</span>
                    {isDup && (
                      <span className={styles.devboxWarn}>
                        Duplicate box name — AVD feed resolves by box name only.
                      </span>
                    )}
                  </div>
                  <div className={styles.devboxActions}>
                    <span
                      className={ui.badge}
                      data-tone={running ? "ok" : starting ? "warn" : "neutral"}
                    >
                      {starting ? "Starting" : formatPowerState(box.powerState)}
                    </span>
                    {running ? (
                      <button
                        type="button"
                        className={ui.primaryButton}
                        disabled={!canConnect}
                        onClick={() => void connectTarget(`avd-devbox://${box.name}`)}
                      >
                        Connect
                      </button>
                    ) : startable ? (
                      <button
                        type="button"
                        disabled={starting || busy || !api}
                        title="Starts this Dev Box via Azure Dev Center (may incur compute charges)"
                        onClick={() => void handleStartBox(box)}
                      >
                        {starting ? "Starting…" : "Start"}
                      </button>
                    ) : (
                      <button type="button" disabled>
                        {starting ? "Starting…" : "Unavailable"}
                      </button>
                    )}
                  </div>
                </li>
              );
            })}
          </ul>
        )}
        {devCenterVaultError === null && !boxesError && visibleBoxes.some(isStartable) && (
          <p className={styles.hint}>
            Starting a stopped or hibernated Dev Box typically takes 30–90 seconds and may incur compute charges.
          </p>
        )}
      </div>

      <details
        className={styles.details}
        open={manualOpen}
        onToggle={(e) => setManualOpen(e.currentTarget.open)}
      >
        <summary className={styles.detailsSummary}>Enter target manually</summary>
        <form className={styles.detailsBody} onSubmit={handleManualSubmit}>
          <div className={styles.field}>
            <label className={styles.fieldLabel} htmlFor="avd-manual-target">
              Target URI or Dev Box name
            </label>
            <div className={styles.inlineSubmit}>
              <input
                id="avd-manual-target"
                className={ui.mono}
                placeholder="avd-devbox://my-dev-box"
                value={manualTarget}
                onChange={(e) => setManualTarget(e.target.value)}
              />
              <button
                type="submit"
                className={ui.primaryButton}
                disabled={!canConnect || !manualTarget.trim()}
              >
                Connect
              </button>
            </div>
          </div>
        </form>
      </details>
    </div>
  );
}
