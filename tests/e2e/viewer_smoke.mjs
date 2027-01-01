import { spawn } from 'node:child_process';
import { accessSync, constants, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, delimiter, join, resolve } from 'node:path';

const repo = resolve(import.meta.dirname, '../..');
const windows = process.platform === 'win32';
const suffix = windows ? '.exe' : '';
const delay = (ms) => new Promise((done) => setTimeout(done, ms));

function findExecutable(name) {
  const paths = basename(name) !== name
    ? [resolve(name)]
    : (process.env.PATH ?? '').split(delimiter).map((dir) => resolve(dir, name));
  for (const path of paths) {
    try {
      accessSync(path, constants.X_OK);
      if (statSync(path).isFile()) return path;
    } catch (error) {
      if (!['ENOENT', 'EACCES', 'ENOTDIR'].includes(error.code)) throw error;
    }
  }
}

function requireBinary(variable, filename) {
  const name = process.env[variable] || join(repo, 'target', 'debug', filename + suffix);
  const binary = findExecutable(name);
  if (!binary) throw new Error(`Not executable: ${name}. Run just build or set ${variable}.`);
  return binary;
}

function withTimeout(promise, label, ms) {
  let timer;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(`Timed out waiting for ${label}`)), ms);
  });
  return Promise.race([promise, timeout]).finally(() => clearTimeout(timer));
}

function startChild(label, executable, args, env = process.env) {
  const child = spawn(executable, args, {
    cwd: repo, env, detached: !windows, stdio: ['ignore', 'ignore', 'pipe'],
  });
  let stderr = '';
  let startError;
  child.stderr.setEncoding('utf8');
  child.stderr.on('data', (text) => { stderr = (stderr + text).slice(-16_384); });
  child.on('error', (error) => { startError = error; });
  const closed = new Promise((done) => child.once('close', done));

  function signal(name) {
    try {
      // Stop the worker and any browser subprocesses as well as their leaders.
      if (windows) child.kill(name);
      else process.kill(-child.pid, name);
    } catch (error) {
      if (error.code !== 'ESRCH') throw error;
    }
  }

  return {
    label,
    get stderr() { return stderr; },
    check() {
      if (startError) throw new Error(`Could not start ${label}: ${startError.message}`);
      if (child.exitCode !== null || child.signalCode !== null) {
        throw new Error(`${label} exited unexpectedly (${child.exitCode ?? child.signalCode})`);
      }
    },
    async stop() {
      if (!child.pid) return closed;
      signal('SIGTERM');
      try {
        await withTimeout(closed, `${label} shutdown`, 2_000);
      } catch {
        signal('SIGKILL');
        await withTimeout(closed, `${label} forced shutdown`, 2_000);
      }
    },
  };
}

function connectCdp(url, browserErrors) {
  const socket = new WebSocket(url);
  const opened = Promise.withResolvers();
  const pending = new Map();
  let lastId = 0;

  function disconnected(error) {
    opened.reject(error);
    for (const request of pending.values()) request.reject(error);
  }

  socket.addEventListener('open', () => opened.resolve());
  socket.addEventListener('error', (event) => disconnected(new Error(event.message || 'DevTools WebSocket error')));
  socket.addEventListener('close', (event) => disconnected(new Error(`DevTools WebSocket closed (${event.code})`)));
  socket.addEventListener('message', ({ data }) => {
    const { id, result, error, method, params } = JSON.parse(data);
    if (id !== undefined) {
      const request = pending.get(id);
      if (!request) return;
      if (error) request.reject(new Error(`${request.method}: ${error.message}`));
      else request.resolve(result);
    } else if (method === 'Runtime.exceptionThrown') {
      const details = params.exceptionDetails;
      browserErrors.push(`Uncaught exception: ${details.exception?.description ?? details.text}`);
    } else if (method === 'Runtime.consoleAPICalled' && params.type === 'error') {
      browserErrors.push(`console.error: ${params.args.map((arg) => arg.description ?? arg.value ?? arg.type).join(' ')}`);
    } else if (method === 'Log.entryAdded' && params.entry.level === 'error') {
      browserErrors.push(`${params.entry.source}: ${params.entry.text} ${params.entry.url ?? ''}`.trim());
    }
  });

  return {
    close: () => socket.close(),
    async request(method, params = {}, sessionId) {
      await withTimeout(opened.promise, 'DevTools WebSocket', 5_000);
      if (socket.readyState !== WebSocket.OPEN) throw new Error('DevTools WebSocket is not open');
      const id = ++lastId;
      const request = Promise.withResolvers();
      pending.set(id, { ...request, method });
      try {
        socket.send(JSON.stringify({ id, method, params, sessionId }));
        return await withTimeout(request.promise, `CDP ${method}`, 5_000);
      } finally {
        pending.delete(id);
      }
    },
  };
}

// Runs in the page: scroll the control into view and verify its center is clickable.
function clickPoint(selector, label) {
  for (const element of document.querySelectorAll(selector)) {
    if ((label !== null && element.textContent.trim() !== label) || element.matches(':disabled') ||
        !element.checkVisibility({ visibilityProperty: true, opacityProperty: true })) continue;
    element.scrollIntoView({ block: 'nearest', inline: 'nearest', behavior: 'instant' });
    const rect = element.getBoundingClientRect();
    const x = rect.left + rect.width / 2;
    const y = rect.top + rect.height / 2;
    if (element.contains(document.elementFromPoint(x, y))) return { x, y };
  }
  return null;
}

const children = [];
const browserErrors = [];
const interruption = new AbortController();
const interrupt = () => interruption.abort(new Error('Viewer smoke test interrupted'));
let scratch;
let daemonToken;
let cdp;
let page;
let refusalExpected = false;
let sessionClosing = false;

function checkHealth() {
  interruption.signal.throwIfAborted();
  for (const child of children) child.check();
  const refusal = refusalExpected
    ? browserErrors.findIndex((error) => error.includes('status of 409') && error.endsWith('/api/v1/sessions/open')) : -1;
  if (refusal >= 0) {
    browserErrors.splice(refusal, 1);
    refusalExpected = false;
  }
  // The viewer lists terminals every few seconds, also while it does not yet know that the session closed.
  const late = sessionClosing
    ? browserErrors.findIndex((error) => error.includes('status of 404') && error.endsWith('/dvc')) : -1;
  if (late >= 0) {
    browserErrors.splice(late, 1);
    sessionClosing = false;
  }
  if (browserErrors.length) throw new Error(`Unexpected browser errors:\n${browserErrors.join('\n')}`);
}

async function waitFor(label, probe) {
  const deadline = Date.now() + 15_000;
  do {
    checkHealth();
    const result = await probe();
    checkHealth();
    if (result) return result;
    await delay(50);
  } while (Date.now() < deadline);
  throw new Error(`Timed out waiting for ${label}`);
}

async function evaluate(fn, ...args) {
  const { result, exceptionDetails } = await page('Runtime.evaluate', {
    expression: `(${fn})(...${JSON.stringify(args)})`, returnByValue: true,
  });
  if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
  return result.value;
}

async function click(selector, label = null) {
  const { x, y } = await waitFor(label ?? selector, () => evaluate(clickPoint, selector, label));
  const mouse = { x, y, button: 'left', clickCount: 1 };
  await page('Input.dispatchMouseEvent', { ...mouse, type: 'mousePressed', buttons: 1 });
  await page('Input.dispatchMouseEvent', { ...mouse, type: 'mouseReleased', buttons: 0 });
}

async function press(key, code, windowsVirtualKeyCode, text) {
  const event = { key, code, windowsVirtualKeyCode };
  await page('Input.dispatchKeyEvent', { ...event, type: text ? 'keyDown' : 'rawKeyDown', text });
  await page('Input.dispatchKeyEvent', { ...event, type: 'keyUp' });
}

process.once('SIGINT', interrupt);
process.once('SIGTERM', interrupt);
try {
  const daemonBin = requireBinary('RDP_USE_BIN', 'rdp-use');
  const workerBin = requireBinary('RDP_WORKER_BIN', 'rdp-worker');
  const viewerDir = join(repo, 'apps', 'viewer', 'dist');
  accessSync(join(viewerDir, 'index.html'), constants.R_OK);
  const chromeNames = process.env.CHROME_BIN ? [process.env.CHROME_BIN]
    : ['google-chrome', 'google-chrome-stable', 'chromium', 'microsoft-edge'].map((name) => name + suffix);
  const chromeBin = chromeNames.values().map(findExecutable).find(Boolean);
  if (!chromeBin) throw new Error('Chrome/Chromium not found; set CHROME_BIN to an executable.');

  scratch = mkdtempSync(join(tmpdir(), 'rdp-viewer-smoke-'));
  const stateDir = join(scratch, 'state');
  const inputLog = join(scratch, 'input.jsonl');
  const certificate = 'c3'.repeat(32);
  const certificateFile = join(scratch, 'certificate');
  writeFileSync(certificateFile, certificate);
  const credentialsFile = join(scratch, 'credentials.json');
  writeFileSync(credentialsFile, JSON.stringify([
    { targetId: 'direct-rdp://agent-host:3389', user: 'operator', password: 'test-pass' },
  ]), { mode: 0o600 });
  const env = { ...process.env };
  for (const name of ['RDP_USE_LISTEN', 'RDP_USE_TOKEN', 'RDP_USE_AGENT_TOKEN', 'RDP_USE_AGENT_TARGETS',
    'RDP_USE_RECORDING', 'RDP_USE_RECORDING_DIR', 'RDP_USE_BOOTSTRAP_DRIVE_DIR']) delete env[name];
  children.push(startChild('daemon', daemonBin, [
    'daemon', '--listen', '127.0.0.1:0', '--worker-bin', workerBin, '--worker-backend', 'mock',
    '--worker-arg', '--input-log', '--worker-arg', inputLog,
    '--worker-arg', '--certificate-file', '--worker-arg', certificateFile, '--viewer-dir', viewerDir,
    '--state-dir', stateDir, '--vault-path', join(scratch, 'vault.json'), '--recording', 'full',
    '--rdp-credentials-file', credentialsFile,
  ], env));
  const { url, operatorToken: token, agentToken } = await waitFor('daemon.json', () => {
    try {
      return JSON.parse(readFileSync(join(stateDir, 'daemon.json'), 'utf8'));
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
    }
  });
  if (!url || !token) throw new Error('daemon.json did not supply a URL and token');
  daemonToken = token;
  console.log('PASS: daemon started with an isolated mock worker');

  const chrome = startChild('Chrome', chromeBin, [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--no-first-run', '--disable-background-networking',
    '--remote-debugging-port=0', `--user-data-dir=${join(scratch, 'chrome')}`, '--window-size=1440,1000', 'about:blank',
  ]);
  children.push(chrome);
  const ws = await waitFor('Chrome DevTools endpoint', () => /DevTools listening on (ws:\/\/\S+)\r?\n/.exec(chrome.stderr)?.[1]);
  cdp = connectCdp(ws, browserErrors);
  const target = await waitFor('Chrome page target', async () => {
    const { targetInfos } = await cdp.request('Target.getTargets');
    return targetInfos.find(({ type, url }) => type === 'page' && url === 'about:blank');
  });
  const { sessionId } = await cdp.request('Target.attachToTarget', { targetId: target.targetId, flatten: true });
  page = (method, params) => cdp.request(method, params, sessionId);
  await Promise.all(['Page.enable', 'Runtime.enable', 'Log.enable'].map((method) => page(method)));

  const axeSource = readFileSync(join(repo, 'apps', 'viewer', 'node_modules', 'axe-core', 'axe.min.js'), 'utf8');
  async function auditDesignInvariants(stageLabel) {
    // 1. Rendered layout & token invariants (zero horizontal overflow, zero 0x0 interactive controls, zero unresolved tokens).
    const layoutIssues = await evaluate(() => {
      const problems = [];
      if (document.documentElement.scrollWidth > window.innerWidth + 1) {
        problems.push(`root horizontal overflow: ${document.documentElement.scrollWidth} > ${window.innerWidth}`);
      }
      for (const el of document.querySelectorAll('button, input, select, summary, [role="tab"]')) {
        if (!el.checkVisibility({ visibilityProperty: true })) continue;
        const rect = el.getBoundingClientRect();
        if (rect.width < 12 || rect.height < 12) {
          problems.push(`collapsed interactive control <${el.tagName.toLowerCase()}> "${(el.textContent || el.getAttribute('aria-label') || '').trim()}" (${Math.round(rect.width)}x${Math.round(rect.height)})`);
        }
      }
      for (const panel of document.querySelectorAll('[data-testid="step-detail"], [data-testid="sessions-panel"]')) {
        if (!panel.checkVisibility({ visibilityProperty: true })) continue;
        if (panel.scrollWidth > panel.clientWidth + 2) {
          problems.push(`panel horizontal overflow on ${panel.dataset.testid}: ${panel.scrollWidth} > ${panel.clientWidth}`);
        }
      }
      // Verify every non-Dockview `var(--*)` token referenced in loaded stylesheets resolves on :root.
      const rootStyle = getComputedStyle(document.documentElement);
      const checkedVars = new Set();
      const varRe = /var\(\s*(--[a-zA-Z0-9_-]+)\s*(?:,[^)]+)?\)/g;
      const scanRules = (rules) => {
        for (const rule of rules) {
          if (rule.cssRules) scanRules(rule.cssRules);
          if (!rule.style) continue;
          const selector = rule.selectorText || '';
          for (let i = 0; i < rule.style.length; i += 1) {
            const prop = rule.style[i];
            const val = rule.style.getPropertyValue(prop);
            if (!val.includes('var(--')) continue;
            varRe.lastIndex = 0;
            let match;
            while ((match = varRe.exec(val)) !== null) {
              const token = match[1];
              // Skip third-party Dockview internal variables (--dv-*) which are scoped to .dockview-theme-fluent.
              if (token.startsWith('--dv-') || checkedVars.has(token)) continue;
              checkedVars.add(token);
              const resolved = rootStyle.getPropertyValue(token).trim();
              if (!resolved) {
                problems.push(`unresolved CSS token ${token} (referenced in "${selector}" -> ${prop})`);
              }
            }
          }
        }
      };
      for (const sheet of document.styleSheets) {
        try {
          scanRules(sheet.cssRules);
        } catch {
          // Ignore cross-origin sheets if any.
        }
      }
      return problems;
    });
    if (layoutIssues.length > 0) {
      throw new Error(`Rendered layout invariant failed (${stageLabel}): ${layoutIssues.join('; ')}`);
    }

    // 2. WCAG 2.1 AA contrast & ARIA audit via axe-core.
    const axeViolations = await evaluate(async (src) => {
      if (!window.axe) {
        (0, eval)(src);
      }
      const results = await window.axe.run(document, {
        runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21aa'] },
        rules: {
          // Third-party Dockview internal tablist container renders draggable dividers.
          'aria-required-children': { enabled: false },
          'region': { enabled: false },
        },
      });
      return results.violations.map((v) => ({
        id: v.id,
        impact: v.impact,
        help: v.help,
        targets: v.nodes.slice(0, 3).map((n) => n.target.join(' ')),
      }));
    }, axeSource);
    if (axeViolations.length > 0) {
      throw new Error(`axe-core WCAG AA audit failed (${stageLabel}): ${JSON.stringify(axeViolations, null, 2)}`);
    }
  }

  const { errorText } = await page('Page.navigate', { url: new URL('/', url).href });
  if (errorText) throw new Error(`Could not navigate to the Viewer: ${errorText}`);
  await waitFor('onboarding panel', () => evaluate(() =>
    Boolean(document.querySelector('[data-testid="desktop-onboarding"]')?.checkVisibility())));
  await auditDesignInvariants('onboarding');

  const agentOpen = await fetch(new URL('/api/v1/sessions/open', url), {
    method: 'POST',
    headers: { Authorization: `Bearer ${agentToken}`, 'Content-Type': 'application/json' },
    body: JSON.stringify({ targetId: 'direct-rdp://agent-host:3389', user: 'operator' }),
    redirect: 'error', signal: AbortSignal.timeout(10_000),
  });
  const refusal = await agentOpen.text();
  if (agentOpen.status !== 409 || !refusal.includes('CERTIFICATE_UNCONFIRMED') || refusal.includes(certificate)) {
    throw new Error(`The agent should wait for a person and not see the certificate: ${refusal}`);
  }
  const shownCertificate = (dialog) => evaluate((selector) =>
    document.querySelector(`${selector} [data-testid="certificate-sha256"]`)?.textContent.replaceAll(':', '').toLowerCase(), dialog);
  await click('[data-testid="pending-certificate"]');
  await waitFor('the certificate the agent ran into', async () =>
    await shownCertificate('[data-testid="pending-certificate-dialog"][open]') === certificate);
  await auditDesignInvariants('pending-certificate-dialog');
  await click('[data-testid="pending-certificate-dialog"] button', 'Trust this server');
  await waitFor('no certificate to be waiting', () => evaluate(() =>
    !document.querySelector('[data-testid="pending-certificate"]') &&
    !document.querySelector('[data-testid="pending-certificate-dialog"]')));
  console.log('PASS: a person confirmed the server that the agent was stopped at');

  await click('button', 'New connection');
  console.log('PASS: Viewer loaded, passed WCAG AA & layout audit, and opened New connection');

  await waitFor('the Direct RDP tab', () => evaluate(() => {
    const tab = [...document.querySelectorAll('dialog[data-testid="new-connection-dialog"][open] button[role="tab"]')]
      .find((button) => button.textContent.trim() === 'Direct RDP');
    if (!tab?.checkVisibility() || tab.disabled) return false;
    tab.click();
    return true;
  }));
  await waitFor('the Direct RDP host field', () => evaluate(() =>
    Boolean(document.querySelector('dialog[data-testid="new-connection-dialog"][open] #rdp-host')?.checkVisibility())));
  await auditDesignInvariants('direct-rdp-dialog');
  await evaluate((values) => {
    const setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
    for (const [id, value] of Object.entries(values)) {
      const input = document.getElementById(id);
      if (!(input instanceof HTMLInputElement)) throw new Error(`Missing input #${id}`);
      setValue.call(input, value);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    }
  }, {
    'rdp-host': '127.0.0.1', 'rdp-port': '3389', 'rdp-username': 'operator',
    'rdp-password': 'test-pass',
  });
  refusalExpected = true;
  await click('dialog[open] button[type="submit"]', 'Connect');
  await waitFor('the certificate to confirm', async () =>
    await shownCertificate('[data-testid="new-connection-dialog"][open]') === certificate);
  await auditDesignInvariants('certificate-confirmation');
  await click('dialog[open] button', 'Trust and connect');
  await waitFor('a rendered remote desktop frame', () => evaluate(() => {
    const image = document.querySelector('img[data-testid="screen-media"]');
    return image?.complete && image.naturalWidth > 0 && image.naturalHeight > 0 &&
      image.getBoundingClientRect().width > 100 && image.checkVisibility();
  }));
  if (await evaluate(() => document.querySelector('[data-testid="screen-frame"]')?.dataset.interactive) !== 'false') {
    throw new Error('Desktop must not accept input before takeover');
  }
  console.log('PASS: Direct RDP displayed a real frame with takeover off');

  await click('[data-testid="takeover-toggle"]', 'Enable takeover');
  await waitFor('interactive takeover', () => evaluate(() => Boolean(document.querySelector('[data-testid="screen-frame"][data-interactive="true"]'))));
  await click('[data-testid="screen-frame"][data-interactive="true"] img[data-testid="screen-media"]');
  if (!await evaluate(() => document.activeElement?.matches('[data-testid="screen-frame"][data-interactive="true"]'))) {
    throw new Error('Clicking the interactive frame did not focus it for keyboard input');
  }
  await press('Enter', 'Enter', 13);
  await press('a', 'KeyA', 65, 'a');

  const actions = await waitFor('three actions at the mock worker', () => {
    const log = readFileSync(inputLog, 'utf8');
    const lines = log.split('\n').slice(0, -1); // The last line can still be in flight.
    return lines.length >= 3 && lines.map((line) => JSON.parse(line));
  });
  const [mouse, enter, character] = actions;
  if (actions.length !== 3 || mouse.type !== 'click' || mouse.button !== 'left' ||
      enter.type !== 'key' || enter.key !== 'Enter' || character.type !== 'type' || character.text !== 'a') {
    throw new Error(`Unexpected input received by the mock worker: ${JSON.stringify(actions)}`);
  }
  await waitFor('desktop input in the Trajectory panel', () => evaluate(() =>
    [...document.querySelectorAll('[data-testid="trajectory-list"] [data-testid="trajectory-op"]')].some((op) => op.textContent.trim() === 'desktop input')));
  // Click a desktop input step and verify the redesigned Step Detail layout & WCAG AA audit.
  await waitFor('click desktop input step', () => evaluate(() => {
    const btn = [...document.querySelectorAll('[data-testid="trajectory-list"] button')]
      .find((b) => b.querySelector('[data-testid="trajectory-op"]')?.textContent.trim() === 'desktop input');
    if (!btn?.checkVisibility()) return false;
    btn.click();
    return true;
  }));
  await waitFor('step detail metadata grid', () => evaluate(() => {
    const detail = document.querySelector('[data-testid="step-detail"]');
    return Boolean(detail?.checkVisibility() && detail.textContent.includes('desktop_input'));
  }));
  await click('[data-testid="step-detail"] summary', 'Recorded content');
  const recorded = await waitFor('the recorded click', () => evaluate(() => {
    const content = document.querySelector('[data-testid="recorded-content"]');
    return content?.checkVisibility() && content.textContent;
  }));
  if (JSON.parse(recorded).actions?.[0]?.type !== 'click') {
    throw new Error(`Step detail did not show the recorded click: ${recorded}`);
  }
  const summaries = await evaluate(() =>
    [...document.querySelectorAll('[data-testid="trajectory-list"] button')]
      .filter((step) => step.querySelector('[data-testid="trajectory-op"]')?.textContent.trim() === 'desktop input')
      .map((step) => step.textContent));
  if (!summaries.length || !summaries.every((text) => text.includes('Human ·'))) {
    throw new Error(`Steps did not say who caused them: ${JSON.stringify(summaries)}`);
  }
  await auditDesignInvariants('active-session-and-step-detail-dark');
  // Toggle theme to Light and verify WCAG AA contrast in Light mode too.
  await evaluate(() => {
    document.documentElement.dataset.theme = 'light';
  });
  await auditDesignInvariants('active-session-and-step-detail-light');
  await evaluate(() => {
    document.documentElement.dataset.theme = 'dark';
  });
  const alert = await evaluate(() => {
    const banner = [...document.querySelectorAll('[data-testid="desktop-input-error"]')]
      .find((element) => element.checkVisibility({ visibilityProperty: true }));
    return banner ? banner.textContent.trim() : null;
  });
  if (alert !== null) throw new Error(`Desktop displayed an input error banner: ${alert}`);
  console.log('PASS: takeover input delivered, Trajectory Detail rendered cleanly, and WCAG AA audit passed');

  async function auditBothThemes(stageLabel) {
    await auditDesignInvariants(stageLabel);
    await evaluate(() => {
      document.documentElement.dataset.theme = 'light';
    });
    try {
      await auditDesignInvariants(`${stageLabel}-light`);
    } finally {
      await evaluate(() => {
        document.documentElement.dataset.theme = 'dark';
      });
    }
  }

  await click('[data-testid="workbench-tab"]', 'Terminals');
  await waitFor('the Terminals panel', () => evaluate(() =>
    Boolean(document.querySelector('[data-testid="terminals-panel"]')?.checkVisibility())));
  await click('[data-testid="terminals-panel"] button', 'New terminal');
  await waitFor('a new agent-held guest terminal', () => evaluate(() =>
    document.querySelectorAll('[data-testid="terminals-panel"] [data-testid="terminal-item"]').length === 1 &&
    document.querySelector('[data-testid="terminal-holder"]')?.textContent.trim() === 'Agent'));
  if (!await evaluate(() => document.querySelector('[data-testid="terminal-input"]')?.disabled)) {
    throw new Error('Terminal input must stay disabled while the agent holds the writer grant');
  }
  const readEpoch = () => Number(document.querySelector('[data-testid="terminal-epoch"]')?.textContent.replace(/\D+/g, ''));
  const agentEpoch = await evaluate(readEpoch);
  await click('[data-testid="terminal-control-toggle"]', 'Take control');
  await waitFor('the Human terminal writer grant with an advanced epoch', () => evaluate((before) =>
    document.querySelector('[data-testid="terminal-holder"]')?.textContent.trim() === 'Human' &&
    Number(document.querySelector('[data-testid="terminal-epoch"]')?.textContent.replace(/\D+/g, '')) > before &&
    document.querySelector('[data-testid="terminal-input"]')?.disabled === false, agentEpoch));
  await evaluate(() => document.querySelector('[data-testid="terminal-input"]').focus());
  await page('Input.insertText', { text: 'echo rdp-use-smoke' });
  await click('[data-testid="terminals-panel"] form button[type="submit"]', 'Send');
  await waitFor('the echoed terminal output', () => evaluate(() =>
    document.querySelector('[data-testid="terminal-output"]')?.textContent.includes('echo rdp-use-smoke') &&
    document.querySelector('[data-testid="terminal-input"]')?.value === ''));
  await auditBothThemes('terminals-panel');
  // Close the guest terminal so output polling ends before the session closes.
  await click('[data-testid="terminal-close"]', 'Close terminal');
  await waitFor('the closed guest terminal', () => evaluate(() =>
    [...document.querySelectorAll('[data-testid="terminal-status"] span')].some((badge) => badge.textContent.trim() === 'Closed') &&
    document.querySelector('[data-testid="terminal-input"]')?.disabled === true));
  console.log('PASS: Terminals panel created a ConPTY, took the Human writer grant, echoed input, and passed WCAG AA');

  await click('[data-testid="takeover-toggle"]', 'Release takeover');
  await waitFor('takeover to release', () => evaluate(() => Boolean(document.querySelector('[data-testid="screen-frame"][data-interactive="false"]'))));
  await click('[data-testid="workbench-tab"]', 'Sessions');
  await waitFor('the full recording notice', () => evaluate(() =>
    document.querySelector('[data-testid="session-list"]')?.textContent.includes('recording everything')));
  await auditBothThemes('sessions-panel');
  sessionClosing = true;
  await click('[data-testid="session-list"] button', 'Close session');
  // Closing the desktop tab can switch Dockview away from Sessions.
  await waitFor('the desktop to return to onboarding', () => evaluate(() =>
    Boolean(document.querySelector('[data-testid="desktop-onboarding"]')?.checkVisibility())));
  await click('[data-testid="workbench-tab"]', 'Sessions');
  await waitFor('the empty Sessions panel', () => evaluate(() =>
    !document.querySelector('[data-testid="session-list"]') && [...document.querySelectorAll('[data-testid="sessions-empty"]')]
      .some((element) => element.textContent.trim().startsWith('No active sessions.') && element.checkVisibility())));
  const response = await fetch(new URL('/api/v1/sessions', url), {
    headers: { Authorization: `Bearer ${token}` }, redirect: 'error', signal: AbortSignal.timeout(5_000),
  });
  if (!response.ok) throw new Error(`GET /api/v1/sessions returned HTTP ${response.status}`);
  const { sessions } = await response.json();
  if (!Array.isArray(sessions) || sessions.length !== 0) {
    throw new Error('Expected the daemon to return sessions: [] after closing the session');
  }
  checkHealth();
  console.log('PASS: takeover released and both Viewer and daemon reported no active sessions');
} catch (error) {
  process.exitCode = 1;
  const redact = (text) => daemonToken ? text.replaceAll(daemonToken, '[redacted]') : text;
  console.error(`FAIL: ${redact(error.stack ?? String(error))}`);
  if (page) {
    try {
      const body = await evaluate(() => document.body?.innerText.trim().slice(0, 1_500) ?? '');
      if (body) console.error(`Viewer text:\n${redact(body)}`);
    } catch { /* The browser may already have exited. */ }
  }
  for (const child of children) {
    if (child.stderr.trim()) console.error(`${child.label} stderr:\n${redact(child.stderr.trim())}`);
  }
} finally {
  cdp?.close();
  const results = await Promise.allSettled(children.map((child) => child.stop()));
  for (const result of results) {
    if (result.status === 'rejected') {
      process.exitCode = 1;
      console.error(`FAIL: cleanup: ${result.reason.message}`);
    }
  }
  if (scratch) {
    try {
      rmSync(scratch, { recursive: true, force: true, maxRetries: 3 });
    } catch (error) {
      process.exitCode = 1;
      console.error(`FAIL: cleanup: ${error.message}`);
    }
  }
  process.removeListener('SIGINT', interrupt);
  process.removeListener('SIGTERM', interrupt);
}

if (!process.exitCode) console.log('PASS: Viewer end-to-end smoke test');
