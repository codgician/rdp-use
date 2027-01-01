import { useState } from "react";
import type { ViewerApi } from "../api";
import ui from "../styles/primitives.module.css";
import type { PendingCertificate } from "../types";
import styles from "./ConnectionDialog.module.css";

interface CertificateConfirmationProps {
  api: ViewerApi | undefined;
  certificate: PendingCertificate;
  busy: boolean;
  dismissLabel: string;
  confirmLabel: string;
  onDismiss: () => void;
  onConfirmed: () => void;
}

function formatSha256(sha256: string): string {
  return (sha256.toUpperCase().match(/../g) ?? []).join(":");
}

// Only a person is shown the fingerprint and can confirm it. @compass person-confirms-server-certificate
export function CertificateConfirmation({
  api,
  certificate,
  busy,
  dismissLabel,
  confirmLabel,
  onDismiss,
  onConfirmed,
}: CertificateConfirmationProps) {
  const [error, setError] = useState("");
  const [confirming, setConfirming] = useState(false);
  const { targetId, sha256, confirmedSha256 } = certificate;

  async function confirm() {
    if (!api) return;
    setError("");
    setConfirming(true);
    try {
      await api.confirmCertificate({ targetId, sha256 });
      onConfirmed();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not confirm the certificate.");
    } finally {
      setConfirming(false);
    }
  }

  return (
    <div className={styles.tabBody} data-testid="certificate-confirmation">
      <p className={ui.notice} data-tone={confirmedSha256 ? undefined : "warn"} role="alert">
        {confirmedSha256
          ? "This server's certificate has changed since you confirmed it. The machine may have been reinstalled, or another machine may be posing as it."
          : "This server's certificate is self-signed or otherwise not trusted by this computer. Windows machines use one by default, so this is normal the first time you connect."}
      </p>
      <dl className={styles.conflictGrid}>
        <dt className={styles.conflictTerm}>Server</dt>
        <dd className={`${styles.conflictVal} ${ui.mono}`}>{targetId}</dd>
        <dt className={styles.conflictTerm}>SHA-256</dt>
        <dd className={`${styles.fingerprint} ${ui.mono}`} data-testid="certificate-sha256">{formatSha256(sha256)}</dd>
        {confirmedSha256 && (
          <>
            <dt className={styles.conflictTerm}>Confirmed before</dt>
            <dd className={`${styles.fingerprint} ${ui.mono}`}>{formatSha256(confirmedSha256)}</dd>
          </>
        )}
      </dl>
      <p className={styles.hint}>
        Compare this with the certificate on the server, or make sure that you reach the server over
        a network you trust. No password has been sent. You are asked again only if the certificate changes.
      </p>
      {error && <p className={ui.notice} role="alert">{error}</p>}
      <div className={styles.footer}>
        <button type="button" onClick={onDismiss} disabled={busy || confirming}>
          {dismissLabel}
        </button>
        <button
          type="button"
          className={ui.primaryButton}
          onClick={() => void confirm()}
          disabled={!api || busy || confirming}
        >
          {confirmLabel}
        </button>
      </div>
    </div>
  );
}
