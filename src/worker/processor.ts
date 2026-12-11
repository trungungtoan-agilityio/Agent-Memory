import type { Compressor } from "../compress/compressor.js";
import { RefusalError } from "../compress/compressor.js";
import type { Settings } from "../config.js";
import type { Store } from "../db/store.js";
import { History } from "../history/history.js";
import type { Session } from "../types.js";

/** Where a session works, so history gets its repository, branch and commit. */
export interface HistoryContext {
  place(session: Session): { repoId: string; root: string; branch: string | null; commit: string | null } | null;
  /** The code-map feature most of these files belong to. */
  featureOf(root: string, files: string[]): string | null;
  /** Items created or changed in this batch (e.g. to write them to the team's .agentmem/). */
  saved?(place: { repoId: string; root: string }, itemIds: number[]): void;
}

export interface Logger {
  info(msg: string): void;
  error(msg: string): void;
}

export const silentLogger: Logger = { info() {}, error() {} };

/**
 * Drains the raw-event queue: takes pending events one session at a time, in
 * batches, and turns them into observations. Writes a summary when asked to
 * (on session end) once that session's queue is empty.
 */
export class Processor {
  private running: Promise<void> | null = null;
  private wakeAgain = false;
  private readonly summaryWanted = new Set<string>();

  constructor(
    private readonly store: Store,
    private readonly compressor: Compressor,
    private readonly settings: Pick<Settings, "batchSize" | "maxAttempts">,
    private readonly log: Logger = silentLogger,
    private readonly historyContext?: HistoryContext,
  ) {
    this.history = new History(store.db);
  }

  readonly history: History;

  /** Ask for a summary of a session once its pending events are processed. */
  requestSummary(sessionId: string): void {
    this.summaryWanted.add(sessionId);
  }

  /**
   * Start draining if not already. Resolves when the queue is empty; a kick
   * during a run joins that run (which then makes one more pass).
   */
  kick(): Promise<void> {
    if (this.running) {
      this.wakeAgain = true;
      return this.running;
    }
    this.running = (async () => {
      try {
        do {
          this.wakeAgain = false;
          while (await this.step()) {
            /* keep going */
          }
          await this.flushSummaries();
        } while (this.wakeAgain);
      } finally {
        this.running = null;
      }
    })();
    return this.running;
  }

  /** Process one batch. Returns false when there is nothing left to do. */
  async step(): Promise<boolean> {
    const sessionId = this.store.nextPendingSession();
    if (!sessionId) return false;
    const session = this.store.getSession(sessionId);
    const events = this.store.pendingEvents(sessionId, this.settings.batchSize);
    if (!session || events.length === 0) return false;
    const ids = events.map((e) => e.id);
    try {
      const place = this.historyContext?.place(session) ?? null;
      const openItems = place ? this.history.open(place.repoId) : [];
      const result = await this.compressor.observe(this.store.promptsFor(sessionId), events, openItems);
      const drafts = result.observations;
      const where = { sessionId, branch: place?.branch ?? null, commit: place?.commit ?? null };
      const savedIds: number[] = [];
      this.store.db.exec("BEGIN IMMEDIATE");
      try {
        this.store.addObservations(sessionId, session.project, drafts, Date.now(), {
          ...where,
          featureOf: place ? (files) => this.historyContext!.featureOf(place.root, files) : undefined,
        });
        if (place) {
          for (const item of result.items) {
            const feature = this.historyContext!.featureOf(place.root, item.files);
            savedIds.push(this.history.create(place.repoId, { ...item, feature }, where));
          }
          for (const u of result.updates) if (this.history.update(u.id, { status: u.status || null, note: u.note }, where)) savedIds.push(u.id);
        }
        this.store.markEventsDone(ids);
        this.store.db.exec("COMMIT");
        if (place && savedIds.length) this.historyContext?.saved?.(place, savedIds);
      } catch (err) {
        this.store.db.exec("ROLLBACK");
        throw err;
      }
      this.log.info(
        `session ${sessionId}: ${events.length} events -> ${drafts.length} observations, ${result.items.length} new items, ${result.updates.length} updates`,
      );
    } catch (err) {
      const msg = (err as Error).message;
      // A refusal won't change on retry: park the batch as failed right away.
      const maxAttempts = err instanceof RefusalError ? 1 : this.settings.maxAttempts;
      this.store.markEventsFailed(ids, msg, maxAttempts);
      this.log.error(`session ${sessionId}: compression failed: ${msg}`);
      if (!(err instanceof RefusalError)) {
        // Back off a little so a broken API key does not spin the loop.
        await new Promise((r) => setTimeout(r, 500));
      }
    }
    return true;
  }

  private async flushSummaries(): Promise<void> {
    for (const sessionId of [...this.summaryWanted]) {
      if (this.store.countPending(sessionId) > 0) continue;
      this.summaryWanted.delete(sessionId);
      const session = this.store.getSession(sessionId);
      if (!session) continue;
      try {
        const draft = await this.compressor.summarize(
          this.store.promptsFor(sessionId),
          this.store.observationsForSession(sessionId),
        );
        if (draft) {
          this.store.addSummary(sessionId, session.project, draft);
          this.log.info(`session ${sessionId}: summary written`);
        }
      } catch (err) {
        this.log.error(`session ${sessionId}: summary failed: ${(err as Error).message}`);
      }
    }
  }
}
