(() => {
  const host = window.location.hostname;
  if (
    host !== "login.microsoftonline.com" &&
    host !== "login.microsoft.com" &&
    host !== "login.live.com" &&
    !host.endsWith(".microsoftonline.com")
  ) {
    return;
  }

  const toBase64Url = (input) => {
    const bytes = input instanceof ArrayBuffer
      ? new Uint8Array(input)
      : ArrayBuffer.isView(input)
        ? new Uint8Array(input.buffer, input.byteOffset, input.byteLength)
        : new Uint8Array(0);
    let bin = "";
    for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
    return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  };

  const fromBase64Url = (b64url) => {
    const pad = "=".repeat((4 - (b64url.length % 4)) % 4);
    const b64 = (b64url + pad).replace(/-/g, "+").replace(/_/g, "/");
    const bin = atob(b64);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    return bytes.buffer;
  };

  const pending = new Map();
  let nextId = 1;

  const removeOverlay = () => {
    const el = document.getElementById("__rdp_use_fido2_overlay");
    if (el) el.remove();
  };

  const showPinPrompt = (rpId) =>
    new Promise((resolve, reject) => {
      removeOverlay();
      const overlay = document.createElement("div");
      overlay.id = "__rdp_use_fido2_overlay";
      overlay.style.cssText =
        "position:fixed;inset:0;z-index:2147483647;background:rgba(15,23,42,0.72);" +
        "display:flex;align-items:center;justify-content:center;font-family:system-ui,sans-serif;";

      const card = document.createElement("div");
      card.style.cssText =
        "background:#1e293b;color:#f8fafc;border:1px solid #475569;border-radius:10px;" +
        "padding:20px 24px;width:360px;box-shadow:0 20px 40px rgba(0,0,0,0.45);";

      const title = document.createElement("div");
      title.textContent = "Security Key (FIDO2)";
      title.style.cssText = "font-size:16px;font-weight:600;margin-bottom:6px;";

      const subtitle = document.createElement("div");
      subtitle.id = "__rdp_use_fido2_status";
      subtitle.textContent = `Enter your security key PIN for ${rpId} (leave blank if none):`;
      subtitle.style.cssText = "font-size:13px;color:#cbd5e1;margin-bottom:14px;line-height:1.4;";

      const form = document.createElement("form");
      const input = document.createElement("input");
      input.type = "password";
      input.autocomplete = "off";
      input.placeholder = "Security key PIN";
      input.style.cssText =
        "width:100%;box-sizing:border-box;padding:9px 11px;border-radius:6px;" +
        "border:1px solid #64748b;background:#0f172a;color:#f8fafc;font-size:14px;margin-bottom:14px;";

      const actions = document.createElement("div");
      actions.style.cssText = "display:flex;justify-content:flex-end;gap:8px;";

      const cancelBtn = document.createElement("button");
      cancelBtn.type = "button";
      cancelBtn.textContent = "Cancel";
      cancelBtn.style.cssText =
        "padding:7px 14px;border-radius:6px;border:1px solid #475569;background:transparent;color:#cbd5e1;cursor:pointer;";

      const okBtn = document.createElement("button");
      okBtn.type = "submit";
      okBtn.textContent = "Continue";
      okBtn.style.cssText =
        "padding:7px 14px;border-radius:6px;border:none;background:#2563eb;color:#fff;font-weight:600;cursor:pointer;";

      cancelBtn.addEventListener("click", () => {
        removeOverlay();
        reject(new DOMException("User cancelled security key prompt", "NotAllowedError"));
      });

      form.addEventListener("submit", (e) => {
        e.preventDefault();
        const pin = input.value;
        input.disabled = true;
        okBtn.disabled = true;
        subtitle.textContent = "Touch your security key (YubiKey) now…";
        subtitle.style.color = "#93c5fd";
        resolve(pin);
      });

      actions.append(cancelBtn, okBtn);
      form.append(input, actions);
      card.append(title, subtitle, form);
      overlay.append(card);
      (document.body || document.documentElement).append(overlay);
      setTimeout(() => input.focus(), 20);
    });

  window.__rdpUseWebAuthnCallback = (id, ok, payload) => {
    removeOverlay();
    const entry = pending.get(id);
    if (!entry) return;
    pending.delete(id);
    if (!ok) {
      entry.reject(new DOMException(String(payload || "Security key error"), "NotAllowedError"));
      return;
    }
    const rawId = fromBase64Url(payload.credentialId);
    const clientDataJSON = fromBase64Url(payload.clientDataJson);
    const authenticatorData = fromBase64Url(payload.authenticatorData);
    const signature = fromBase64Url(payload.signature);
    const userHandle = payload.userHandle ? fromBase64Url(payload.userHandle) : null;
    entry.resolve({
      id: payload.credentialId,
      rawId,
      type: "public-key",
      authenticatorAttachment: "cross-platform",
      response: {
        clientDataJSON,
        authenticatorData,
        signature,
        userHandle,
      },
      getClientExtensionResults: () => ({}),
    });
  };

  if (typeof window.PublicKeyCredential === "undefined") {
    window.PublicKeyCredential = function PublicKeyCredential() {};
  }
  window.PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable = async () => false;
  window.PublicKeyCredential.isConditionalMediationAvailable = async () => false;

  const log = (message) => {
    try {
      window.ipc.postMessage(JSON.stringify({ type: "debug_log", message: String(message) }));
    } catch {}
  };

  window.addEventListener("error", (e) => log(`window.error: ${e.message}`));
  window.addEventListener("unhandledrejection", (e) => log(`unhandledrejection: ${e.reason}`));

  const origGet = navigator.credentials?.get?.bind(navigator.credentials);
  const customGet = async (options) => {
    log(`navigator.credentials.get called; hasPublicKey=${Boolean(options && options.publicKey)}`);
    if (!options || !options.publicKey) {
      if (origGet) return origGet(options);
      return null;
    }
    const pk = options.publicKey;
    log(`publicKey rpId=${pk.rpId || window.location.hostname} allowCredentials=${Array.isArray(pk.allowCredentials) ? pk.allowCredentials.length : 0} uv=${pk.userVerification || ""}`);
    const rpId = pk.rpId || window.location.hostname;
    const challengeB64Url = toBase64Url(pk.challenge);
    const clientDataJson = JSON.stringify({
      type: "webauthn.get",
      challenge: challengeB64Url,
      origin: window.location.origin,
      crossOrigin: false,
    });
    const allowCredentials = Array.isArray(pk.allowCredentials)
      ? pk.allowCredentials.map((c) => toBase64Url(c.id))
      : [];

    const pin = await showPinPrompt(rpId);
    const id = String(nextId++);
    return new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject });
      window.ipc.postMessage(
        JSON.stringify({
          type: "webauthn_get",
          id,
          rpId,
          clientDataJson,
          allowCredentials,
          pin: pin.length > 0 ? pin : null,
        }),
      );
    });
  };

  try {
    Object.defineProperty(navigator, "credentials", {
      value: {
        get: customGet,
        create: async () => {
          throw new DOMException("Registration not supported in sign-in window", "NotSupportedError");
        },
        preventSilentAccess: async () => {},
      },
      configurable: true,
    });
  } catch {
    if (navigator.credentials) {
      navigator.credentials.get = customGet;
    }
  }
  try {
    window.ipc.postMessage(JSON.stringify({ type: "bridge_ready", host }));
  } catch {}
})();
