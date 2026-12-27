import { useCallback, useEffect, useRef, useState } from "react";
import { ShieldQuestionRegular } from "@fluentui/react-icons";
import type { ViewerApi } from "../api";
import type { PendingCertificate } from "../types";
import { shortTargetName } from "../WorkbenchContext";
import { CertificateConfirmation } from "./CertificateConfirmation";
import styles from "./ConnectionDialog.module.css";

const POLL_MS = 3000;

/** Shows the person that a connection, usually the agent's, waits for them. */
export function PendingCertificates({ api, className }: { api: ViewerApi | undefined; className: string | undefined }) {
  const [waiting, setWaiting] = useState<PendingCertificate[]>([]);
  const [shown, setShown] = useState<PendingCertificate>();
  const dialogRef = useRef<HTMLDialogElement>(null);

  const refresh = useCallback(async (signal?: AbortSignal) => {
    if (!api) return;
    try {
      const { certificates } = await api.pendingCertificates(signal);
      if (!signal?.aborted) setWaiting(certificates);
    } catch {
      // The next poll retries.
    }
  }, [api]);

  useEffect(() => {
    setWaiting([]);
    const controller = new AbortController();
    void refresh(controller.signal);
    const poller = window.setInterval(() => void refresh(controller.signal), POLL_MS);
    return () => {
      controller.abort();
      window.clearInterval(poller);
    };
  }, [refresh]);

  useEffect(() => {
    if (shown) dialogRef.current?.showModal();
  }, [shown]);

  const first = waiting[0];
  return (
    <>
      {first && (
        <button
          type="button"
          className={className}
          data-testid="pending-certificate"
          onClick={() => setShown(first)}
          title="A connection waits for you to confirm the server's certificate"
        >
          <ShieldQuestionRegular fontSize={14} />
          {waiting.length === 1
            ? `Confirm server: ${shortTargetName(first.targetId)}`
            : `${waiting.length} servers to confirm`}
        </button>
      )}
      {shown && (
        <dialog
          ref={dialogRef}
          className={styles.dialog}
          data-testid="pending-certificate-dialog"
          aria-labelledby="pending-certificate-title"
          onClose={() => setShown(undefined)}
        >
          <div className={styles.head}>
            <h2 id="pending-certificate-title" className={styles.title}>Confirm this server</h2>
          </div>
          <div className={styles.body}>
            <CertificateConfirmation
              api={api}
              certificate={shown}
              busy={false}
              dismissLabel="Not now"
              confirmLabel="Trust this server"
              onDismiss={() => setShown(undefined)}
              onConfirmed={() => {
                setShown(undefined);
                void refresh();
              }}
            />
          </div>
        </dialog>
      )}
    </>
  );
}
