import { useState } from "react";
import type { FormEvent } from "react";
import { EyeOffRegular, EyeRegular } from "@fluentui/react-icons";
import ui from "../styles/primitives.module.css";
import type { OpenSessionRequest } from "../types";
import styles from "./ConnectionDialog.module.css";

interface DirectRdpConnectionProps {
  busy: boolean;
  onConnect: (request: OpenSessionRequest) => Promise<void>;
  onCancel: () => void;
  onError: (message: string) => void;
}

const RESOLUTIONS = [
  { label: "Default (1280 × 720 for new sessions)", value: "" },
  { label: "1600 × 900", value: "1600x900" },
  { label: "1920 × 1080", value: "1920x1080" },
  { label: "2560 × 1440", value: "2560x1440" },
  { label: "3840 × 2160", value: "3840x2160" },
] as const;

function normalizeSha256Pin(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const withoutPrefix = trimmed.replace(/^sha256:/i, "");
  const hex = withoutPrefix.replace(/:/g, "");
  if (!/^[0-9a-fA-F]{64}$/.test(hex)) return null;
  return `sha256:${hex.toLowerCase()}`;
}

function formatHostForUri(host: string): string {
  const trimmed = host.trim();
  if (trimmed.includes(":") && !trimmed.startsWith("[")) {
    return `[${trimmed}]`;
  }
  return trimmed;
}

export function DirectRdpConnection({
  busy,
  onConnect,
  onCancel,
  onError,
}: DirectRdpConnectionProps) {
  const [host, setHost] = useState("");
  const [port, setPort] = useState("3389");
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [showPassword, setShowPassword] = useState(false);

  const [advancedOpen, setAdvancedOpen] = useState(true);
  const [domain, setDomain] = useState("");
  const [tlsPin, setTlsPin] = useState("");
  const [resolution, setResolution] = useState("");

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const cleanHost = host.trim();
    if (!cleanHost) {
      onError("Host is required.");
      return;
    }
    const parsedPort = Number(port.trim() || "3389");
    if (!Number.isInteger(parsedPort) || parsedPort < 1 || parsedPort > 65535) {
      onError("Port must be an integer between 1 and 65535.");
      return;
    }
    const cleanUser = username.trim();
    if (!cleanUser) {
      onError("Username is required.");
      return;
    }
    if (!password) {
      onError("Password is required for Direct RDP.");
      return;
    }
    const normalizedPin = normalizeSha256Pin(tlsPin);
    if (!normalizedPin) {
      setAdvancedOpen(true);
      onError("A valid TLS SHA-256 certificate pin (64 hex characters) is required for Direct RDP.");
      return;
    }

    const cleanDomain = domain.trim();
    let width: number | undefined;
    let height: number | undefined;
    if (resolution) {
      const [w, h] = resolution.split("x").map(Number);
      if (w && h) {
        width = w;
        height = h;
      }
    }

    onError("");
    const targetId = `direct-rdp://${formatHostForUri(cleanHost)}:${parsedPort}`;
    await onConnect({
      targetId,
      user: cleanUser,
      tlsFingerprint: normalizedPin,
      directAuth: {
        username: cleanUser,
        password,
        ...(cleanDomain ? { domain: cleanDomain } : {}),
      },
      ...(width !== undefined ? { width } : {}),
      ...(height !== undefined ? { height } : {}),
    });
    setPassword("");
  }

  return (
    <form className={styles.tabBody} onSubmit={(e) => void handleSubmit(e)}>
      <div className={styles.rowHost}>
        <div className={styles.field}>
          <label className={styles.fieldLabel} htmlFor="rdp-host">Host</label>
          <input
            id="rdp-host"
            className={ui.mono}
            placeholder="192.168.1.42 or host.local"
            value={host}
            onChange={(e) => setHost(e.target.value)}
            required
          />
        </div>
        <div className={styles.field}>
          <label className={styles.fieldLabel} htmlFor="rdp-port">Port</label>
          <input
            id="rdp-port"
            className={ui.mono}
            type="number"
            min={1}
            max={65535}
            value={port}
            onChange={(e) => setPort(e.target.value)}
            required
          />
        </div>
      </div>

      <div className={styles.field}>
        <label className={styles.fieldLabel} htmlFor="rdp-username">Username</label>
        <input
          id="rdp-username"
          autoComplete="username"
          placeholder="Administrator"
          value={username}
          onChange={(e) => setUsername(e.target.value)}
          required
        />
      </div>

      <div className={styles.field}>
        <label className={styles.fieldLabel} htmlFor="rdp-password">Password</label>
        <div className={styles.passwordWrap}>
          <input
            id="rdp-password"
            type={showPassword ? "text" : "password"}
            autoComplete="off"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
            required
          />
          <button
            type="button"
            className={ui.quietButton}
            onClick={() => setShowPassword((prev) => !prev)}
            aria-label={showPassword ? "Hide password" : "Show password"}
          >
            {showPassword ? <EyeOffRegular fontSize={14} /> : <EyeRegular fontSize={14} />}
            {showPassword ? "Hide" : "Show"}
          </button>
        </div>
      </div>

      <details
        className={styles.details}
        open={advancedOpen}
        onToggle={(e) => setAdvancedOpen(e.currentTarget.open)}
      >
        <summary className={styles.detailsSummary}>
          Advanced · {tlsPin.trim() ? "TLS pin provided" : "TLS pin required"}
        </summary>
        <div className={styles.detailsBody}>
          <div className={styles.field}>
            <label className={styles.fieldLabel} htmlFor="rdp-tls-pin">TLS SHA-256 pin</label>
            <input
              id="rdp-tls-pin"
              className={ui.mono}
              placeholder="sha256:0123abcd..."
              value={tlsPin}
              onChange={(e) => setTlsPin(e.target.value)}
              required
            />
            <p className={styles.hint}>
              Verify this server’s certificate fingerprint with your administrator before connecting. Fingerprints are never auto-trusted.
            </p>
          </div>

          <div className={styles.rowEqual}>
            <div className={styles.field}>
              <label className={styles.fieldLabel} htmlFor="rdp-domain">Domain (optional)</label>
              <input
                id="rdp-domain"
                placeholder="CONTOSO"
                value={domain}
                onChange={(e) => setDomain(e.target.value)}
              />
            </div>
            <div className={styles.field}>
              <label className={styles.fieldLabel} htmlFor="rdp-resolution">Resolution</label>
              <select
                id="rdp-resolution"
                value={resolution}
                onChange={(e) => setResolution(e.target.value)}
              >
                {RESOLUTIONS.map((opt) => (
                  <option key={opt.value} value={opt.value}>{opt.label}</option>
                ))}
              </select>
            </div>
          </div>
        </div>
      </details>

      <div className={styles.footer}>
        <button type="button" onClick={onCancel} disabled={busy}>
          Cancel
        </button>
        <button type="submit" className={ui.primaryButton} disabled={busy}>
          {busy ? "Connecting…" : "Connect"}
        </button>
      </div>
    </form>
  );
}
