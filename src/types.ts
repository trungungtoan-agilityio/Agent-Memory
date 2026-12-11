export const OBSERVATION_TYPES = ["decision", "bugfix", "feature", "refactor", "discovery", "change"] as const;
export type ObservationType = (typeof OBSERVATION_TYPES)[number];

export interface Session {
  id: string;
  project: string;
  cwd: string;
  started_at: number;
  ended_at: number | null;
  status: "active" | "ended";
  claude_pid?: number | null;
  root?: string | null;
  branch?: string | null;
  repo_id?: string | null;
  transcript_offset?: number;
}

export interface Prompt {
  id: number;
  session_id: string;
  prompt_number: number;
  text: string;
  created_at: number;
}

export interface RawEvent {
  id: number;
  session_id: string;
  tool_name: string;
  input: string;
  output: string;
  created_at: number;
  status: "pending" | "done" | "failed";
  attempts: number;
  error: string | null;
}

/** What the compressor produces; the store adds ids, session and time. */
export interface ObservationDraft {
  type: ObservationType;
  title: string;
  narrative: string;
  facts: string[];
  concepts: string[];
  files: string[];
}

export interface Observation extends ObservationDraft {
  id: number;
  /** Code-map feature most of its files belong to. */
  feature?: string | null;
  pinned?: boolean;
  used_at?: number | null;
  session_id: string;
  project: string;
  created_at: number;
}

export interface SummaryDraft {
  request: string;
  investigated: string;
  learned: string;
  completed: string;
  next_steps: string;
}

export interface Summary extends SummaryDraft {
  id: number;
  session_id: string;
  project: string;
  created_at: number;
}
