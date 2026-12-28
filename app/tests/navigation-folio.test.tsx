import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { act, render, screen, waitFor } from "@testing-library/react";
import type { Message, Session } from "@armillary/model";
import { installIpcShim, type IpcShim } from "../src/presentation/ipcShim";
import { resetClientState } from "../src/api/client";
import { resetArchiveClient } from "../src/api/archive";
import { StandaloneNavigation, useNavigation } from "../src/navigation";
import { FolioView } from "../src/views/FolioView";
import { tourAction } from "../src/presentation/locators";

const SID = "a".repeat(64);
const OTHER = "b".repeat(64);

function session(id: string, title: string): Session {
  return {
    id,
    agent_id: "claude-code",
    title,
    model: null,
    status: "unknown",
    turns: 2,
    started_at: 1_791_850_000_000,
    usage: { observations: [], semantics: "unknown" },
    provenance: {
      adapter_id: "claude-code",
      adapter_version: "1.0.0",
      checkpoint: { digest: "d", offset: 0, records: 0, revision: 1 },
      file_identity: "f",
      generation: 1,
      source_id: "s",
      source_path: "a.jsonl",
      store: { canonical_root: "/tmp/x", id: "st", namespace: "claude-history", profile_id: "p" },
    },
  };
}

function conversation(sessionId: string, count: number): Message[] {
  const out: Message[] = [];
  for (let seq = 1; seq <= count; seq += 1) {
    if (seq % 3 === 1) {
      out.push({ id: `${sessionId}-${seq}`, session_id: sessionId, seq, role: "user", blocks: [{ type: "text", text: `Prompt number ${seq}` }] });
    } else if (seq % 3 === 2) {
      out.push({
        id: `${sessionId}-${seq}`,
        session_id: sessionId,
        seq,
        role: "assistant",
        blocks: [
          { type: "text", text: `Reply number ${seq}` },
          { type: "tool_call", call_id: `c${seq}`, name: "Bash", input: { command: `echo ${seq}` }, files: [] },
        ],
      });
    } else {
      out.push({
        id: `${sessionId}-${seq}`,
        session_id: sessionId,
        seq,
        role: "user",
        blocks: [{ type: "tool_result", call_id: `c${seq - 1}`, output: `out ${seq - 1}` }],
      });
    }
  }
  return out;
}

let shim: IpcShim | null = null;

function fakeCore(messagesBySession: Record<string, Message[]>, sessions: Session[]) {
  shim = installIpcShim((command, args) => {
    if (command === "session_get") {
      const s = sessions.find((x) => x.id === args.id);
      return s ?? Promise.reject({ code: "not_found", message: "session not found" });
    }
    if (command === "sessions_query") {
      return { items: sessions.slice(0, 1), total: sessions.length, limit: 1, offset: 0 };
    }
    if (command === "messages_page") {
      const all = messagesBySession[String(args.id)] ?? [];
      const limit = Number(args.limit);
      const offset = Number(args.offset);
      return { items: all.slice(offset, offset + limit), total: all.length, limit, offset };
    }
    return null;
  });
  return shim;
}

function Opener({ id, seq, block }: { id: string; seq?: number; block?: number }) {
  const nav = useNavigation();
  return (
    <button type="button" onClick={() => nav.openSession(id, seq === undefined ? null : { seq, message_id: `${id}-${seq}`, block_index: block })}>
      open {id.slice(0, 1)} {seq ?? ""}
    </button>
  );
}

function ViewProbe() {
  return <output data-testid="view">{useNavigation().view}</output>;
}

beforeEach(() => {
  resetClientState();
  resetArchiveClient();
});

afterEach(() => {
  shim?.uninstall();
  shim = null;
});

describe("navigation", () => {
  it("openSession switches to the Folio and carries the anchor", async () => {
    fakeCore({ [SID]: conversation(SID, 6) }, [session(SID, "Radar sweep tuning")]);
    render(
      <StandaloneNavigation initialView="search">
        <ViewProbe />
        <Opener id={SID} seq={5} />
      </StandaloneNavigation>,
    );
    expect(screen.getByTestId("view").textContent).toBe("search");
    act(() => screen.getByRole("button").click());
    expect(screen.getByTestId("view").textContent).toBe("folio");
  });

  it("registers openSession for the presentation tour", () => {
    render(
      <StandaloneNavigation initialView="orrery">
        <ViewProbe />
      </StandaloneNavigation>,
    );
    const open = tourAction("openSession");
    expect(open).not.toBeNull();
    act(() => {
      open!(SID);
    });
    expect(screen.getByTestId("view").textContent).toBe("folio");
  });

  it("is inert outside a provider", () => {
    render(<ViewProbe />);
    expect(screen.getByTestId("view").textContent).toBe("orrery");
  });
});

describe("FolioView on the contract", () => {
  it("opens the target session through session_get and messages_page, every page, in order", async () => {
    const fake = fakeCore({ [SID]: conversation(SID, 450) }, [session(SID, "Radar sweep tuning")]);
    render(
      <StandaloneNavigation initialView="search">
        <Opener id={SID} />
        <FolioView />
      </StandaloneNavigation>,
    );
    act(() => screen.getByRole("button", { name: /open a/ }).click());
    await waitFor(() => expect(screen.getByRole("heading", { level: 1 }).textContent).toBe("Radar sweep tuning"));
    await waitFor(() => expect(document.querySelector("[data-folio-state='ready']")).not.toBeNull());
    const pages = fake.calls.filter((c) => c.command === "messages_page").map((c) => c.args.offset);
    expect(pages).toEqual([0, 200, 400]);
    await waitFor(() => expect(document.querySelector("[data-folio-scroll]")?.getAttribute("data-total-blocks")).toBe("300"));
    // tool results correlated into the margin notes of their calls, unknown model stays unknown
    expect(document.querySelector("[data-tool='Bash']")?.textContent).toContain("echo 2");
    expect(document.querySelector("[data-tool='Bash']")?.textContent).toContain("out 2");
    expect(document.body.textContent).toContain("model unknown");
    expect(document.body.textContent).not.toContain("Demo data");
  });

  it("opens at the search hit anchor", async () => {
    fakeCore({ [SID]: conversation(SID, 30) }, [session(SID, "Radar sweep tuning")]);
    render(
      <StandaloneNavigation initialView="search">
        <Opener id={SID} seq={14} />
        <FolioView />
      </StandaloneNavigation>,
    );
    act(() => screen.getByRole("button", { name: /open a/ }).click());
    await waitFor(() => {
      const current = document.querySelector(".folio-row[data-current='true']") as HTMLElement | null;
      expect(current?.dataset.seq).toBe("14");
    });
  });

  it.each([
    [2, 0, "First paragraph"],
    [2, 2, "Last paragraph"],
    [350, 2, "Last paragraph"],
    [351, 0, "out 350"],
  ] as const)("scrolls to the hit in message %i, block %i", async (seq, block, expected) => {
    const messages = conversation(SID, seq > 200 ? 450 : 6);
    const reply = messages[seq % 3 === 0 ? seq - 2 : seq - 1];
    reply.blocks[0] = { type: "text", text: "First paragraph\n\n" + "long reply ".repeat(250) };
    reply.blocks.push({ type: "text", text: "Last paragraph" });
    fakeCore({ [SID]: messages }, [session(SID, "Two hits")]);
    const original = HTMLElement.prototype.scrollIntoView;
    const scrolled: HTMLElement[] = [];
    HTMLElement.prototype.scrollIntoView = function () { scrolled.push(this); };
    try {
      render(
        <StandaloneNavigation initialView="search">
          <Opener id={SID} seq={seq} block={block} />
          <FolioView />
        </StandaloneNavigation>,
      );
      act(() => screen.getByRole("button", { name: /open a/ }).click());
      await waitFor(() => {
        const target = scrolled.at(-1);
        if (seq % 3 === 0) {
          expect(target?.matches("[data-marginalia]")).toBe(true);
          expect(target?.textContent).toContain(expected);
        } else {
          expect(target?.textContent === expected).toBe(true);
        }
      });
    } finally {
      if (original) HTMLElement.prototype.scrollIntoView = original;
      else Reflect.deleteProperty(HTMLElement.prototype, "scrollIntoView");
    }
  });

  it("builds the reader of a long session a few times, not once for every page", async () => {
    const all = conversation(SID, 6000);
    let pages = 0;
    shim = installIpcShim(async (command, args) => {
      if (command === "session_get") return session(SID, "Long session");
      if (command === "sessions_query") return { items: [], total: 0, limit: 1, offset: 0 };
      pages += 1;
      await new Promise((resolve) => setTimeout(resolve, 5));
      const offset = Number(args.offset);
      return { items: all.slice(offset, offset + Number(args.limit)), total: all.length, limit: args.limit, offset };
    });
    const built: number[] = [];
    const observer = new MutationObserver(() => {
      const blocks = Number(document.querySelector("[data-folio-scroll]")?.getAttribute("data-total-blocks") ?? 0);
      if (blocks && blocks !== built.at(-1)) built.push(blocks);
    });
    observer.observe(document.body, { childList: true, subtree: true, attributes: true });
    try {
      render(
        <StandaloneNavigation initialView="search">
          <Opener id={SID} />
          <FolioView />
        </StandaloneNavigation>,
      );
      act(() => screen.getByRole("button", { name: /open a/ }).click());
      await waitFor(() => expect(built.at(-1)).toBe(4000), { timeout: 20_000 });
    } finally {
      observer.disconnect();
    }
    expect(pages).toBe(30);
    // The first page is there at once, the last one completes it.
    expect(built[0]).toBe(134);
    expect(built.length).toBeLessThan(8);
    expect(document.body.textContent).not.toContain("Loaded ");
  }, 30_000);

  it.each([{ seq: 1000 }, { message_id: `${SID}-1000` }])("shows the page with the anchor %o as soon as it is there", async (anchor) => {
    const all = conversation(SID, 3000);
    let release = () => {};
    const held = new Promise<void>((resolve) => { release = resolve; });
    shim = installIpcShim(async (command, args) => {
      if (command === "session_get") return session(SID, "Long session");
      if (command === "sessions_query") return { items: [], total: 0, limit: 1, offset: 0 };
      const offset = Number(args.offset);
      if (offset >= 1000) await held;
      return { items: all.slice(offset, offset + Number(args.limit)), total: all.length, limit: args.limit, offset };
    });
    function Open() {
      const nav = useNavigation();
      return <button type="button" onClick={() => nav.openSession(SID, anchor)}>open</button>;
    }
    render(
      <StandaloneNavigation initialView="search">
        <Open />
        <FolioView />
      </StandaloneNavigation>,
    );
    act(() => screen.getByRole("button", { name: "open" }).click());
    // 1,000 is on the fifth page, which is neither the first one nor twice as much as shown before.
    await waitFor(() => expect(document.querySelector<HTMLElement>(".folio-row[data-current='true']")?.dataset.seq).toBe("1000"));
    release();
    await waitFor(() => expect(document.querySelector("[data-folio-scroll]")?.getAttribute("data-total-blocks")).toBe("2000"));
    expect(document.querySelector<HTMLElement>(".folio-row[data-current='true']")?.dataset.seq).toBe("1000");
  });

  it("warns when a search hit is beyond the reader limit and keeps the partial session readable", async () => {
    const messages = Array.from({ length: 20001 }, (_, i): Message => ({
      id: `${SID}-${i + 1}`, session_id: SID, seq: i + 1, role: "assistant",
      blocks: [{ type: "text", text: `Reply ${i + 1}` }],
    }));
    fakeCore({ [SID]: messages }, [session(SID, "Long session")]);
    render(
      <StandaloneNavigation initialView="search">
        <Opener id={SID} seq={20001} />
        <FolioView />
      </StandaloneNavigation>,
    );
    act(() => screen.getByRole("button", { name: /open a/ }).click());
    await screen.findByRole("heading", { name: "Long session" });
    expect(document.body.textContent).toContain("Showing only the first 20000 of 20001 messages");
    expect(document.body.textContent).toContain("The requested message is not shown");
  });

  it("with no target opens the most recent session", async () => {
    const fake = fakeCore({ [OTHER]: conversation(OTHER, 3) }, [session(OTHER, "Newest session")]);
    render(
      <StandaloneNavigation initialView="folio">
        <FolioView />
      </StandaloneNavigation>,
    );
    await waitFor(() => expect(screen.getByRole("heading", { level: 1 }).textContent).toBe("Newest session"));
    expect(fake.calls[0]).toEqual({ command: "sessions_query", args: { query: { limit: 1 } } });
  });

  it("shows a typed error instead of mock data when the core fails", async () => {
    shim = installIpcShim(() => Promise.reject({ code: "archive_failed", message: "disk unavailable" }));
    render(
      <StandaloneNavigation initialView="folio">
        <FolioView />
      </StandaloneNavigation>,
    );
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("disk unavailable"));
    expect(document.body.textContent).not.toContain("Demo data");
  });

  it("marks mock data as demo data when there is no core", async () => {
    render(
      <StandaloneNavigation initialView="folio">
        <FolioView />
      </StandaloneNavigation>,
    );
    await waitFor(() => expect(document.querySelector("[data-folio-state='ready']")).not.toBeNull());
    expect(screen.getByText("Demo data")).toBeTruthy();
  });
});
