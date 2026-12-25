import { describe, it, expect, beforeEach } from "vitest";
import {
  sessions_query,
  sessionsQueryAll,
  setArchiveClient,
  MockArchiveClient,
  MAX_PAGE,
  search,
  resetArchiveClient,
  generateSyntheticSessions,
  formatDuration,
  formatDateHeading,
} from "../src/api/archive";

describe("Archive API Client and Mock Data", () => {
  beforeEach(() => {
    resetArchiveClient();
  });

  it("queries sessions with default pagination", async () => {
    const page = await sessions_query();
    expect(page.items.length).toBeGreaterThan(0);
    expect(page.total).toBeGreaterThanOrEqual(page.items.length);
    expect(page.limit).toBe(50);
    expect(page.offset).toBe(0);

    const first = page.items[0];
    expect(first).toHaveProperty("id");
    expect(first).toHaveProperty("agent_id");
    expect(first).toHaveProperty("project_root");
    expect(first).toHaveProperty("title");
    expect(first).toHaveProperty("started_at");
    expect(first).toHaveProperty("turns");
    expect(first).toHaveProperty("usage");
    expect(first).toHaveProperty("provenance");
  });

  it("filters sessions by agent", async () => {
    const page = await sessions_query({ agent: "claude-code" });
    expect(page.items.length).toBeGreaterThan(0);
    page.items.forEach((s) => {
      expect(s.agent_id).toBe("claude-code");
    });
  });

  it("filters sessions by project", async () => {
    const page = await sessions_query({ project: "agent-hub" });
    expect(page.items.length).toBeGreaterThan(0);
    page.items.forEach((s) => {
      expect(s.project_root).toContain("agent-hub");
    });
  });

  it("filters sessions by status", async () => {
    const page = await sessions_query({ status: "done" });
    expect(page.items.length).toBeGreaterThan(0);
    page.items.forEach((s) => {
      expect(s.status).toBe("done");
    });
  });

  it("filters sessions by model", async () => {
    const page = await sessions_query({ model: "claude-3-5-sonnet" });
    expect(page.items.length).toBeGreaterThan(0);
    page.items.forEach((s) => {
      expect(s.model).toContain("claude-3-5-sonnet");
    });
  });

  it("filters sessions by date range (from and to)", async () => {
    const all = await sessions_query({ limit: 100 });
    const mid = all.items[Math.floor(all.items.length / 2)].started_at ?? 0;

    const pageFrom = await sessions_query({ from: mid });
    pageFrom.items.forEach((s) => {
      expect(s.started_at ?? 0).toBeGreaterThanOrEqual(mid);
    });

    const pageTo = await sessions_query({ to: mid });
    pageTo.items.forEach((s) => {
      expect(s.started_at ?? 0).toBeLessThanOrEqual(mid);
    });
  });

  it("supports pagination with limit and offset", async () => {
    const page1 = await sessions_query({ limit: 2, offset: 0 });
    const page2 = await sessions_query({ limit: 2, offset: 2 });

    expect(page1.items.length).toBe(2);
    expect(page2.items.length).toBe(2);
    expect(page1.items[0].id).not.toBe(page2.items[0].id);
  });

  it("keeps every session once when an import adds a newer row between pages", async () => {
    const rows = generateSyntheticSessions(MAX_PAGE + 1);
    const initial = new MockArchiveClient(rows, []);
    const updated = new MockArchiveClient([...rows, { ...rows[0], id: "new", started_at: rows[0].started_at! + 1 }], []);
    const first = initial.sessions_query.bind(initial);
    initial.sessions_query = async (filter) => {
      initial.sessions_query = updated.sessions_query.bind(updated);
      return first(filter);
    };
    setArchiveClient(initial);
    const page = await sessionsQueryAll();
    expect(page.items.map((s) => s.id)).toEqual(
      (await updated.sessions_query({ limit: rows.length + 1 })).items.map((s) => s.id),
    );
  });

  it("returns the sessions it read, each of them once, when the archive keeps growing", async () => {
    const rows = generateSyntheticSessions(MAX_PAGE + 1);
    const client = new MockArchiveClient(rows, []);
    let added: typeof rows = [];
    let calls = 0;
    client.sessions_query = async (filter) => {
      if (++calls > 9) throw new Error("Too many attempts");
      added = [{ ...rows[0], id: `new-${calls}`, started_at: rows[0].started_at! + calls }, ...added];
      return new MockArchiveClient([...added, ...rows], []).sessions_query(filter);
    };
    setArchiveClient(client);
    const ids = (await sessionsQueryAll()).items.map((s) => s.id);
    expect(new Set(ids).size).toBe(ids.length);
    for (const row of rows) expect(ids).toContain(row.id);
  });

  it("searches prompts, tools, and files with ranked snippets", async () => {
    const hits = await search("contrast");
    expect(hits.length).toBeGreaterThan(0);

    const hit = hits[0];
    expect(hit).toHaveProperty("session_id");
    expect(hit).toHaveProperty("seq");
    expect(hit).toHaveProperty("kind");
    expect(hit).toHaveProperty("text");
    expect(hit.text).not.toContain("<mark>");
    expect(hit.highlights.length).toBeGreaterThan(0);
    for (const [a, b] of hit.highlights) expect(hit.text.slice(a, b).toLowerCase()).toBe("contrast");
    expect(hit).toHaveProperty("score");
    expect(hit.score).toBeGreaterThan(0);
    expect(hit).toHaveProperty("at");
  });

  it("filters search by agent and project", async () => {
    const hits = await search("archive", {
      agent: "codex-cli",
      project: "agent-hub",
    });
    hits.forEach((h) => {
      if (h.agent_id) expect(h.agent_id).toBe("codex-cli");
      if (h.project_root) expect(h.project_root).toContain("agent-hub");
    });
  });

  it("generates 10,000 synthetic sessions efficiently", () => {
    const start = performance.now();
    const largeDataset = generateSyntheticSessions(10000);
    const elapsed = performance.now() - start;

    expect(largeDataset.length).toBe(10000);
    expect(elapsed).toBeLessThan(1000); // Must generate 10k items well under 1 second
  });

  it("formats durations without em or en dashes", () => {
    const d1 = formatDuration(1000, 75000);
    expect(d1).toBe("1m 14s");
    expect(d1).not.toContain("—");
    expect(d1).not.toContain("–");

    const ongoing = formatDuration(1000, null);
    // No end time recorded is unknown, not "active": the archive cannot know the session is still running.
    expect(ongoing).toBe("No end recorded");
    expect(formatDuration(null, 5000)).toBe("Unknown");
  });

  it("formats date headings cleanly", () => {
    const heading = formatDateHeading(1776096000000);
    expect(heading).toBeTruthy();
    expect(heading).not.toContain("—");
    expect(heading).not.toContain("–");
  });
});
