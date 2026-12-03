// The turn ledger's review (actions/turnLedger.ts): what one agent turn changed, the dependencies it added,
// lines that look like keys and files another agent also changed, with Undo / Redo.

import { useEffect, useState } from "react";
import { useT } from "../../i18n";
import { closeTurnView, findTurn, openTurn, redoTurn, undoBlocker, undoTurn, useTurns } from "../../actions/turnLedger";
import { useApp } from "../../store/appStore";
import { Button } from "../ui/Button";
import { Modal } from "../ui/Modal";
import "../../styles/turns.css";

const STATUS: Record<string, string> = { A: "+", M: "~", D: "−", T: "~" };

export function TurnDialog({ turnId }: { turnId: string }) {
  const t = useT();
  // Re-render on ledger changes (undo / redo).
  const byPane = useTurns((s) => s.byPane);
  const turn = findTurn(turnId);
  const name = useApp((s) => s.persisted.sessions.find((m) => m.id === turn?.paneId)?.name ?? "");
  // Undo / Redo wait while a turn in the folder is being recorded, which also ends with time: re-check each
  // second, only while the dialog is open.
  const [, recheck] = useState(0);
  useEffect(() => {
    const h = window.setInterval(() => recheck((n) => n + 1), 1000);
    return () => window.clearInterval(h);
  }, []);
  if (!turn) return null;
  const { review, overlaps } = turn;
  const blocker = undoBlocker(turn);
  // A task can span several turns (a prompt answered in between): the pane's earlier ones stay reachable.
  const list = byPane[turn.paneId] ?? [];
  const at = list.findIndex((x) => x.id === turn.id);
  const footer = (
    <>
      <Button disabled={at <= 0} onClick={() => openTurn(list[at - 1].id)}>
        {t("turns.prev")}
      </Button>
      <Button disabled={at < 0 || at >= list.length - 1} onClick={() => openTurn(list[at + 1].id)}>
        {t("turns.next")}
      </Button>
      {turn.undone ? (
        <Button disabled={!!blocker} title={blocker ?? undefined} onClick={() => void redoTurn(turn)}>
          {t("turns.redo")}
        </Button>
      ) : (
        <Button variant="danger" disabled={!!blocker} title={blocker ?? undefined} onClick={() => void undoTurn(turn)}>
          {t("turns.undo")}
        </Button>
      )}
      <Button variant="primary" onClick={closeTurnView}>
        {t("common.close")}
      </Button>
    </>
  );
  return (
    <Modal title={t("turns.dialogTitle", { name })} onClose={closeTurnView} footer={footer} width={620}>
      <div className="turn-review">
        {turn.undone && <div className="callout">{t("turns.undoneNote")}</div>}
        {turn.shared && turn.shared.length > 0 && <div className="callout">{t("turns.sharedNote", { names: turn.shared.join(", ") })}</div>}
        {review.secrets.length > 0 && (
          <section className="callout is-error">
            <strong>{t("turns.secretsTitle")}</strong>
            <ul className="mono">
              {review.secrets.map((s) => (
                <li key={`${s.path}:${s.line}`}>
                  {s.path}:{s.line} <span className="turn-dim">({s.kind})</span>
                </li>
              ))}
            </ul>
            <div className="turn-dim">{t("turns.secretsHint")}</div>
          </section>
        )}
        {review.depsAdded.length > 0 && (
          <section className="callout">
            <strong>{t("turns.depsTitle")}</strong>
            <ul className="mono">
              {review.depsAdded.map((d) => (
                <li key={d}>{d}</li>
              ))}
            </ul>
            <div className="turn-dim">{t("turns.depsHint")}</div>
          </section>
        )}
        {overlaps.length > 0 && (
          <section className="callout">
            <strong>{t("turns.overlapTitle")}</strong>
            <ul>
              {overlaps.map((o) => (
                <li key={o.paneId}>
                  {o.name}: <span className="mono">{o.files.slice(0, 6).join(", ")}</span>
                  {o.files.length > 6 ? ` +${o.files.length - 6}` : ""}
                </li>
              ))}
            </ul>
          </section>
        )}
        <section>
          <div className="micro-label">{t("turns.filesTitle", { count: review.files.length })}</div>
          <ul className="turn-files mono">
            {review.files.slice(0, 200).map((f) => (
              <li key={f.path} className={`is-${f.status}`}>
                <span className="turn-status">{STATUS[f.status] ?? f.status}</span> {f.path}
              </li>
            ))}
          </ul>
          {turn.to.skipped > 0 && <div className="turn-dim">{t("turns.skippedNote", { count: turn.to.skipped })}</div>}
        </section>
      </div>
    </Modal>
  );
}

export function TurnHost() {
  const viewing = useTurns((s) => s.viewing);
  return viewing ? <TurnDialog key={viewing} turnId={viewing} /> : null;
}
