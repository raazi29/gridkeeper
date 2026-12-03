// Settings › Remote machines: servers sessions can run on over SSH (src-tauri/src/remote.rs). An agent there
// runs in tmux, so it keeps working while this PC sleeps or Gridkeeper restarts, and costs this PC one small
// ssh process. "Test" connects without prompts and lists what the server has. The Oracle Cloud guide gives
// the steps and a setup script to paste into a terminal pane on the new server.

import { useState } from "react";
import { useT } from "../../i18n";
import { errorMessage, ipc } from "../../lib/ipc";
import { DEFAULT_TEST_RUN_SETTINGS, type RemoteCheck, type RemoteHost } from "../../lib/types";
import { useApp } from "../../store/appStore";
import { confirmDialog } from "../../store/uiStore";
import { Button } from "../ui/Button";
import { Field, Input, Select } from "../ui/Field";
import { copyText } from "../util/pick";
import "../../styles/remote.css";

/** Pasted into a terminal pane on a fresh Ubuntu server (Oracle's default image). */
export const SETUP_SCRIPT = [
  "sudo apt-get update && sudo apt-get install -y tmux git curl",
  "curl -fsSL https://claude.ai/install.sh | bash",
  'grep -q ".local/bin" ~/.profile || echo \'export PATH="$HOME/.local/bin:$PATH"\' >> ~/.profile',
  "exec bash -l",
  "claude   # sign in once: open the link it prints on this PC",
].join("\n");

const EMPTY: RemoteHost = { id: "", name: "", host: "", user: "ubuntu", port: null, identityFile: null, defaultDir: "~" };

/** A host as typed (pure): trimmed, port 1-65535 or null, empty key file = null. */
export function normalizeHost(h: RemoteHost): RemoteHost {
  const port = h.port != null && Number.isInteger(h.port) && h.port > 0 && h.port < 65536 ? h.port : null;
  const key = h.identityFile?.trim() || null;
  return { ...h, name: h.name.trim(), host: h.host.trim(), user: h.user.trim(), port, identityFile: key, defaultDir: h.defaultDir.trim() || "~" };
}

/** Why a host can't be saved, or null (pure). Mirrors remote.rs validate_host. */
export function hostProblem(h: RemoteHost): "host" | "user" | null {
  const bad = (s: string) => !s || s.startsWith("-") || /[\s\u0000-\u001f]/.test(s);
  if (bad(h.host.trim())) return "host";
  if (h.user.trim() && bad(h.user.trim())) return "user";
  return null;
}

function setHosts(next: RemoteHost[]) {
  useApp.getState().updateSettings({ remoteHosts: next });
}

function CheckLine({ c }: { c: RemoteCheck }) {
  const t = useT();
  if (!c.ok) return <div className="field-msg is-error">{t("remote.checkFailed", { error: c.error ?? "?" })}</div>;
  const has = (ok: boolean, name: string) => (
    <span key={name} className={`chip ${ok ? "tone-ok" : "tone-warn"}`}>
      {ok ? "✓" : "✗"} {name}
    </span>
  );
  return (
    <div className="remote-check">
      <span>{t("remote.connected", { system: c.system ?? "?" })}</span>
      {c.memAvailableMib != null && <span className="muted">{t("remote.memFree", { gb: (c.memAvailableMib / 1024).toFixed(1) })}</span>}
      {has(c.tmux, "tmux")}
      {has(c.claude, "claude")}
      {has(c.codex, "codex")}
      {has(c.git, "git")}
      {(!c.tmux || !c.claude) && <div className="field-msg is-warn">{t("remote.missingTools")}</div>}
    </div>
  );
}

function HostEditor({ initial, onDone }: { initial: RemoteHost; onDone: () => void }) {
  const t = useT();
  const [h, setH] = useState<RemoteHost>(initial);
  const [submitted, setSubmitted] = useState(false);
  const problem = hostProblem(h);
  const save = () => {
    setSubmitted(true);
    if (problem) return;
    const host = normalizeHost({ ...h, id: h.id || crypto.randomUUID() });
    const list = useApp.getState().persisted.settings.remoteHosts ?? [];
    setHosts(list.some((x) => x.id === host.id) ? list.map((x) => (x.id === host.id ? host : x)) : [...list, host]);
    onDone();
  };
  return (
    <div className="remote-editor form">
      <div className="remote-grid">
        <Field label={t("remote.name")} htmlFor="rh-name">
          <Input id="rh-name" value={h.name} onChange={(e) => setH({ ...h, name: e.target.value })} placeholder={t("remote.namePlaceholder")} />
        </Field>
        <Field label={t("remote.host")} htmlFor="rh-host" error={submitted && problem === "host" ? t("remote.hostInvalid") : null} hint={t("remote.hostHint")}>
          <Input id="rh-host" mono value={h.host} invalid={submitted && problem === "host"} onChange={(e) => setH({ ...h, host: e.target.value })} placeholder="203.0.113.7" />
        </Field>
        <Field label={t("remote.user")} htmlFor="rh-user" error={submitted && problem === "user" ? t("remote.userInvalid") : null}>
          <Input id="rh-user" mono value={h.user} onChange={(e) => setH({ ...h, user: e.target.value })} placeholder="ubuntu" />
        </Field>
        <Field label={t("remote.port")} htmlFor="rh-port">
          <Input
            id="rh-port"
            mono
            inputMode="numeric"
            value={h.port ?? ""}
            onChange={(e) => setH({ ...h, port: e.target.value.trim() ? Number(e.target.value) : null })}
            placeholder="22"
          />
        </Field>
      </div>
      <Field label={t("remote.keyFile")} htmlFor="rh-key" hint={t("remote.keyFileHint")}>
        <Input id="rh-key" mono value={h.identityFile ?? ""} onChange={(e) => setH({ ...h, identityFile: e.target.value })} placeholder="C:\Users\you\.ssh\oracle.key" />
      </Field>
      <Field label={t("remote.defaultDir")} htmlFor="rh-dir" hint={t("remote.defaultDirHint")}>
        <Input id="rh-dir" mono value={h.defaultDir} onChange={(e) => setH({ ...h, defaultDir: e.target.value })} placeholder="~/project" />
      </Field>
      <div className="mode-row">
        <Button size="sm" variant="primary" onClick={save}>
          {t("common.save")}
        </Button>
        <Button size="sm" onClick={onDone}>
          {t("common.cancel")}
        </Button>
      </div>
    </div>
  );
}

function HostRow({ h }: { h: RemoteHost }) {
  const t = useT();
  const [editing, setEditing] = useState(false);
  const [check, setCheck] = useState<RemoteCheck | null>(null);
  const [testing, setTesting] = useState(false);
  const inUse = useApp((s) => s.persisted.sessions.filter((m) => m.remote?.hostId === h.id).length);
  if (editing) return <HostEditor initial={h} onDone={() => setEditing(false)} />;
  const test = async () => {
    setTesting(true);
    setCheck(null);
    try {
      setCheck(await ipc.remoteCheck(h));
    } catch (e) {
      setCheck({ ok: false, system: null, tmux: false, claude: false, codex: false, git: false, memAvailableMib: null, error: errorMessage(e) });
    } finally {
      setTesting(false);
    }
  };
  const remove = async () => {
    const ok = await confirmDialog({
      title: t("remote.removeTitle", { name: h.name || h.host }),
      message: inUse > 0 ? t("remote.removeInUse", { count: inUse }) : t("remote.removeMessage"),
      confirmLabel: t("common.delete"),
      danger: true,
    });
    if (ok) setHosts((useApp.getState().persisted.settings.remoteHosts ?? []).filter((x) => x.id !== h.id));
  };
  return (
    <div className="remote-row">
      <div className="remote-row-head">
        <div className="remote-row-title">
          <strong>{h.name || h.host}</strong>
          <span className="mono muted">
            {h.user ? `${h.user}@` : ""}
            {h.host}
            {h.port ? `:${h.port}` : ""} · {h.defaultDir || "~"}
          </span>
          {inUse > 0 && <span className="chip">{t("remote.sessions", { count: inUse })}</span>}
        </div>
        <div className="remote-row-actions">
          <Button size="sm" onClick={() => void test()} disabled={testing}>
            {testing ? t("remote.testing") : t("remote.test")}
          </Button>
          <Button size="sm" onClick={() => setEditing(true)}>
            {t("common.edit")}
          </Button>
          <Button size="sm" variant="danger" onClick={() => void remove()}>
            {t("common.delete")}
          </Button>
        </div>
      </div>
      {check && <CheckLine c={check} />}
    </div>
  );
}

export function RemoteHostsSettings() {
  const t = useT();
  const hosts = useApp((s) => s.persisted.settings.remoteHosts ?? []);
  const [adding, setAdding] = useState(false);
  const [guide, setGuide] = useState(false);
  return (
    <div className="form">
      <p className="settings-intro">{t("remote.intro")}</p>
      {hosts.map((h) => (
        <HostRow key={h.id} h={h} />
      ))}
      {hosts.length === 0 && !adding && <div className="muted">{t("remote.none")}</div>}
      {adding ? (
        <HostEditor initial={EMPTY} onDone={() => setAdding(false)} />
      ) : (
        <div className="mode-row">
          <Button size="sm" variant="primary" onClick={() => setAdding(true)}>
            {t("remote.add")}
          </Button>
          <Button size="sm" onClick={() => setGuide((g) => !g)} aria-expanded={guide}>
            {t("remote.oracleGuide")}
          </Button>
        </div>
      )}
      {guide && (
        <div className="callout remote-guide" role="note">
          <strong>{t("remote.oracleTitle")}</strong>
          <ol>
            <li>{t("remote.oracleStep1")}</li>
            <li>{t("remote.oracleStep2")}</li>
            <li>{t("remote.oracleStep3")}</li>
            <li>{t("remote.oracleStep4")}</li>
            <li>{t("remote.oracleStep5")}</li>
          </ol>
          <pre className="remote-script mono">{SETUP_SCRIPT}</pre>
          <div className="mode-row">
            <Button size="sm" onClick={() => void copyText(SETUP_SCRIPT)}>
              {t("remote.copyScript")}
            </Button>
          </div>
          <div className="muted">{t("remote.oracleLimits")}</div>
        </div>
      )}
      {hosts.length > 0 && <TestRunsOn hosts={hosts} />}
      <div className="muted">{t("remote.localOnly")}</div>
    </div>
  );
}

/** Where test runs (and the merge gate's runs) execute: here, or on a remote machine (src-tauri/src/remote_tests.rs). */
function TestRunsOn({ hosts }: { hosts: RemoteHost[] }) {
  const t = useT();
  const testRuns = useApp((s) => s.persisted.settings.testRuns ?? DEFAULT_TEST_RUN_SETTINGS);
  const value = hosts.some((h) => h.id === testRuns.remoteHostId) ? testRuns.remoteHostId! : "";
  return (
    <Field label={t("remote.testRunsOn")} htmlFor="st-remote-tests" hint={t("remote.testRunsOnHint")}>
      <Select
        id="st-remote-tests"
        value={value}
        onChange={(e) => useApp.getState().updateSettings({ testRuns: { ...testRuns, remoteHostId: e.currentTarget.value || null } })}
      >
        <option value="">{t("remote.testRunsHere")}</option>
        {hosts.map((h) => (
          <option key={h.id} value={h.id}>
            {h.name || h.host}
          </option>
        ))}
      </Select>
    </Field>
  );
}
