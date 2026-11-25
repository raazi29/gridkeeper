// Start an agent on a mission task: the task menu (Mission Control graph and board) opens the New Session
// dialog pre-filled for that task: a short name (its @owner tag), the builder role, a new worktree on a
// `gk/<slug>` branch when the project is a git repo, and a one-line starter prompt naming the task. You
// review everything there; nothing starts until you press Start. After the launch the task gets the new
// session as owner (conflict-checked mission.md write) and the starter prompt waits for a safe moment
// (armStarterPrompt: never while the agent is asking something).

import { slugify } from "../lib/missionDoc";
import type { SessionId } from "../lib/types";
import { useUi } from "../store/uiStore";
import { brainBriefsOn } from "../store/brain";
import { brainBriefText } from "../lib/brain";
import { assignTaskToSession } from "./missionAssign";
import { armStarterPrompt } from "./starterPrompt";

export interface TaskRef {
  /** 0-based line of the task in mission.md (as the board reports it). */
  line: number;
  /** The task's text (without the checkbox and owners), used as a guard and in the prompt. */
  text: string;
  projectDir: string;
}

const STOP = new Set(["a", "an", "the", "and", "or", "to", "of", "for", "in", "on", "with", "at", "by", "from", "into"]);

/** Session name / owner tag for a task: up to three meaningful words, slugified, at most 24 characters. */
export function taskAgentName(text: string): string {
  const words = text
    .replace(/[`*_#[\]()]/g, " ")
    .split(/\s+/)
    .map((w) => slugify(w))
    .filter((w) => w && !STOP.has(w));
  let out = "";
  for (const w of words.slice(0, 3)) {
    const next = out ? `${out}-${w}` : w;
    if (next.length > 24) break;
    out = next;
  }
  return out || "task";
}

/** Branch for a task's worktree. */
export function taskBranch(name: string): string {
  return `gk/${name}`;
}

export function missionPathOf(projectDir: string): string {
  const sep = projectDir.includes("\\") && !projectDir.includes("/") ? "\\" : "/";
  return `${projectDir.replace(/[\\/]+$/, "")}${sep}.gridkeeper${sep}mission.md`;
}

/** The one line typed into the new agent. Pure. */
export function taskStartPrompt(missionPath: string, owner: string, taskText: string, brainLine: string | null): string {
  const task = taskText.replace(/\s+/g, " ").trim().replace(/"/g, "'");
  const parts = [
    `You are @${owner} on this team. Your task, from ${missionPath}: "${task}".`,
    `In that file mark the task '[~]' with @${owner} when you start, '[x]' when done, '[!] reason' if blocked; don't edit other people's tasks.`,
    "Work and commit on your current branch. When you finish, summarise what changed and how you tested it.",
  ];
  if (brainLine) parts.push(brainLine);
  return parts.join(" ");
}

/** Opens the New Session dialog for a task (in the workspace's active group, or `groupId`). */
export function startAgentOnTask(task: TaskRef, groupId?: string): void {
  useUi.getState().openDialog({ kind: "newSession", groupId, task });
}

/** Called by the dialog once the session exists: owner tag on the task, then the starter prompt. */
export function afterTaskSessionCreated(id: SessionId, owner: string, task: TaskRef): void {
  void assignTaskToSession(id, task.line, task.text);
  const mission = missionPathOf(task.projectDir);
  const brain = brainBriefsOn(task.projectDir) ? brainBriefText(mission) : null;
  armStarterPrompt(id, taskStartPrompt(mission, owner, task.text, brain));
}
