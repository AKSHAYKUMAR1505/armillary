import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { installIpcShim, type IpcShim } from "../src/presentation/ipcShim";
import { resetClientState } from "../src/api/client";
import { FirstRunGate } from "../src/firstrun/FirstRunGate";
import { App } from "../src/App";

// The real FirstRun needs WebGL; this stub only marks that the plaque is showing.
vi.mock("@orrery/firstrun", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@orrery/firstrun")>();
  const R = await import("react");
  function FirstRun() {
    return R.createElement("div", { "data-testid": "firstrun-stub" }, "plaque");
  }
  return { ...actual, FirstRun };
});

let shim: IpcShim | null = null;

function core(status: { consented: boolean; completed: boolean }, extra: Record<string, unknown> = {}): IpcShim {
  const answers: Record<string, unknown> = {
    firstrun_status: status,
    firstrun_reset: { consented: status.consented, completed: false },
    firstrun_fps_enabled: false,
    firstrun_plan: null,
    display_context: { home: "/tmp/fake-home", home_canonical: "/tmp/fake-home" },
    sessions_query: { items: [], total: 0, limit: 50, offset: 0 },
    live_list: [],
    agents_list: [],
    archive_status: { ok: true, path: null, message: null },
    archive_delete: { consented: false, completed: false },
    ...extra,
  };
  shim = installIpcShim((command) => {
    const v = answers[command];
    return typeof v === "function" ? (v as () => unknown)() : v ?? null;
  });
  return shim;
}

function mount() {
  return render(
    <FirstRunGate>
      {(api) => (
        <App
          onReplayFirstRun={api.replay}
          accessGranted={api.accessGranted}
          onDeleteArchive={api.deleteArchive}
        />
      )}
    </FirstRunGate>,
  );
}

const READS = ["live_list", "agents_list", "config_list", "import_now", "pty_open"];
const commands = () => (shim?.calls ?? []).map((c) => c.command);

beforeEach(() => {
  resetClientState();
  localStorage.clear();
  window.history.replaceState({}, "", "/");
});

afterEach(() => {
  cleanup();
  shim?.uninstall();
  shim = null;
});

describe("no access after Not now (R2-REV-1)", () => {
  it("shows the not-given-access state in the views that read agent folders and calls none of their commands", async () => {
    core({ consented: false, completed: true });
    mount();
    expect(await screen.findByText("Armillary has not been given access")).toBeInTheDocument();
    for (const view of ["Field Guide", "Switchboard", "Launchpad", "Search"]) {
      if (view === "Search") {
        fireEvent.click(within(screen.getByRole("navigation", { name: "Observatory Views" })).getByRole("button", { name: /Search/ }));
        await waitFor(() => expect(document.querySelector('[data-view="search"]')).not.toBeNull());
        continue;
      }
      fireEvent.click(within(screen.getByRole("navigation", { name: "Observatory Views" })).getByRole("button", { name: new RegExp(view) }));
      await waitFor(() => expect(document.querySelector(`[data-view="${view === "Field Guide" ? "field-guide" : view.toLowerCase()}"] [data-no-access]`)).not.toBeNull());
    }
    for (const c of READS) expect(commands()).not.toContain(c);
  });

  it("opens archived history without requesting agent detection after Not now", async () => {
    core({ consented: false, completed: true });
    mount();
    fireEvent.click(await screen.findByRole("button", { name: /^Almanac/ }));
    expect(await screen.findByText(/No sessions yet/)).toBeInTheDocument();
    expect(commands()).toContain("sessions_query");
    expect(commands()).not.toContain("agents_list");
  });

  it("the Give access button replays the consent plaque", async () => {
    core({ consented: false, completed: true });
    mount();
    fireEvent.click(await screen.findByRole("button", { name: "Give access" }));
    expect(await screen.findByTestId("firstrun-stub")).toBeInTheDocument();
    expect(commands()).toContain("firstrun_reset");
  });
});

describe("Almanac agent filter", () => {
  it("reports detection errors while keeping archived history available", async () => {
    core({ consented: true, completed: true }, {
      agents_list: () => { throw new Error("Detection unavailable"); },
    });
    mount();
    fireEvent.click(await screen.findByRole("button", { name: /^Almanac/ }));
    expect(await screen.findByText(/No sessions yet/)).toBeInTheDocument();
    expect(screen.getByRole("alert")).toHaveTextContent("Detection unavailable");
  });
});

describe("Delete archive and reset (R2-REV-3)", () => {
  it("asks first, then deletes, clears local storage and returns to the plaque", async () => {
    core({ consented: true, completed: true });
    localStorage.setItem("armillary:recent_launches", JSON.stringify([{ agentId: "x", cwd: "/tmp/p" }]));
    localStorage.setItem("armillary.theme", "light");
    mount();
    fireEvent.click(await screen.findByRole("button", { name: "Delete archive and reset" }));
    const dialog = await screen.findByRole("alertdialog", { name: "Delete the archive?" });
    // Cancel keeps everything.
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(commands()).not.toContain("archive_delete");

    fireEvent.click(screen.getByRole("button", { name: "Delete archive and reset" }));
    fireEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Delete archive" }));
    expect(await screen.findByTestId("firstrun-stub")).toBeInTheDocument();
    expect(commands()).toContain("archive_delete");
    expect(commands()).not.toContain("firstrun_reset");
    expect(localStorage.getItem("armillary:recent_launches")).toBeNull();
    expect(localStorage.getItem("armillary.theme")).toBeNull();
  });

  it("a failed delete says so and stays put", async () => {
    core({ consented: true, completed: true }, {});
    shim!.uninstall();
    shim = installIpcShim((command) => {
      if (command === "archive_delete") throw { code: "archive_failed", message: "could not remove the archive file" };
      if (command === "firstrun_status") return { consented: true, completed: true };
      if (command === "sessions_query") return { items: [], total: 0, limit: 50, offset: 0 };
      if (command === "live_list" || command === "agents_list") return [];
      return null;
    });
    mount();
    fireEvent.click(await screen.findByRole("button", { name: "Delete archive and reset" }));
    fireEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Delete archive" }));
    expect(await screen.findByText(/could not remove the archive file/)).toBeInTheDocument();
    expect(screen.queryByTestId("firstrun-stub")).toBeNull();
  });
});

describe("Delete archive and reset: partial delete (V-REG-10)", () => {
  it("says the archive was partly deleted when the core emptied it but could not remove a file", async () => {
    shim = installIpcShim((command) => {
      if (command === "archive_delete")
        throw { code: "partly_deleted", message: "the archive was emptied, but not everything was removed (could not remove firstrun.json)." };
      if (command === "firstrun_status") return { consented: true, completed: true };
      if (command === "sessions_query") return { items: [], total: 0, limit: 50, offset: 0 };
      if (command === "live_list" || command === "agents_list") return [];
      return null;
    });
    mount();
    fireEvent.click(await screen.findByRole("button", { name: "Delete archive and reset" }));
    const dialog = await screen.findByRole("alertdialog");
    expect(within(dialog).getByText(/copies kept by "Move it aside"/)).toBeInTheDocument();
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete archive" }));
    expect(await screen.findByText(/^Partly deleted: the archive was emptied/)).toBeInTheDocument();
    expect(screen.queryByText(/was not deleted/)).toBeNull();
  });
});

describe("Switchboard refusal notes (R2-RC-1)", () => {
  it("names a link that leaves its folder separately from a credential file", async () => {
    const { AgentColumn } = await import("../src/views/Switchboard/AgentColumn");
    render(
      <AgentColumn
        agent={{
          agent: "codex-cli",
          displayName: "Codex CLI",
          vendor: "OpenAI",
          servers: [],
          rules: [],
          skipped: [
            { path: "evilrepo/.codex/config.toml", reason: "linkOutsideFolder" },
            { path: "~/.codex/auth.json", reason: "credentialFile" },
          ],
          notes: ["could not parse ~/.codex/config.toml"],
        }}
      />,
    );
    expect(screen.getByText(/is a link that leads outside its folder, not opened/)).toBeInTheDocument();
    expect(screen.getByText(/holds credentials, never opened/)).toBeInTheDocument();
  });
});

describe("Field Guide: oversized files (R2-RC-3)", () => {
  it("shows 'Skipped, too large' for a file over the 64 MiB read limit", async () => {
    let stored: unknown[] = [];
    core({ consented: true, completed: true }, { import_diagnostics: () => stored });
    const { FieldGuideView } = await import("../src/views/FieldGuide");
    render(<FieldGuideView initialAgents={[]} />);
    await waitFor(() => expect(shim!.listenerCount("import:progress")).toBeGreaterThan(0));
    // The importer stores a notice before it sends the event.
    stored = [{ source_key: "a".repeat(64), code: "limit", message: "Skipped, too large (over 64 MiB): projects/p/big.jsonl", retryable: false }];
    shim!.emit("import:progress", {
      agentId: "claude-code",
      phase: "progress",
      sessionsImported: 0,
      sessionsKnown: 1,
      error: "Skipped, too large (over 64 MiB): projects/p/big.jsonl",
      projects: [],
    });
    expect(await screen.findByText(/Skipped, too large \(over 64 MiB\): projects\/p\/big\.jsonl/)).toBeInTheDocument();
  });

  // P2-2 / V-REG-8: the launch import and the first-run import run while the Field Guide is not
  // open, so the view also reads the skips the archive kept, once, when it opens.
  it("shows a skip from an earlier import when it opens, without a running import", async () => {
    core(
      { consented: true, completed: true },
      {
        import_diagnostics: [
          { source_key: "a".repeat(64), code: "incomplete", message: "read did not produce a complete batch", retryable: true },
          { source_key: "a".repeat(64), code: "limit", message: "Skipped, too large (over 64 MiB): tasks/t1/api_conversation_history.json", retryable: false },
          { source_key: "a".repeat(64), code: "limit", message: "Skipped, too large (over 64 MiB): tasks/t1/api_conversation_history.json", retryable: false },
          { source_key: "b".repeat(64), code: "io", message: "IO error: permission denied", retryable: true },
        ],
      },
    );
    const { FieldGuideView } = await import("../src/views/FieldGuide");
    render(<FieldGuideView initialAgents={[]} />);
    const notes = await screen.findAllByText(/Skipped, too large \(over 64 MiB\): tasks\/t1\/api_conversation_history\.json/);
    expect(notes).toHaveLength(1);
    expect(screen.queryByText(/permission denied/)).toBeNull();
  });

  it("shows a damaged file until an import finds it repaired", async () => {
    const row = (code: string, message: string) => ({ source_key: "a".repeat(64), code, message, retryable: false });
    const text = "Not updated, damaged line in brain/u1/transcript.jsonl";
    let stored = [row("incomplete", "read did not produce a complete batch"), row("damaged_line", text), row("parse", "Parse error: line 2: EOF")];
    core({ consented: true, completed: true }, { import_diagnostics: () => stored });
    const { FieldGuideView } = await import("../src/views/FieldGuide");
    render(<FieldGuideView initialAgents={[]} />);
    const note = await screen.findByText(text);
    expect(note.closest(".fg-notice")).toHaveAttribute("role", "status");
    expect(screen.queryByText(/Parse error/)).toBeNull();
    await waitFor(() => expect(shim!.listenerCount("import:progress")).toBeGreaterThan(0));

    const emit = (agentId: string, phase: string, error: string | null) =>
      shim!.emit("import:progress", { agentId, phase, sessionsImported: 0, sessionsKnown: 1, error, projects: [] });
    const other = "Not updated, damaged line in projects/p/s.jsonl";
    stored = [...stored, row("damaged_line", other)];
    emit("claude-code", "progress", other);
    expect(await screen.findByText(other)).toBeInTheDocument();
    stored = [row("damaged_line", other)];
    emit("", "finished", null);
    await waitFor(() => expect(screen.queryByText(text)).toBeNull());
    expect(screen.getByText(other)).toBeInTheDocument();
    stored = [];
    emit("", "finished", null);
    await waitFor(() => expect(screen.queryByText(other)).toBeNull());
  });

  it("names a refused copy without showing the internal session diagnostic", async () => {
    const text = "Not updated, conflicting messages in projects/app/copy.jsonl";
    const row = (code: string, message: string) => ({ source_key: "a".repeat(64), code, message, retryable: false });
    core(
      { consented: true, completed: true },
      { import_diagnostics: [row("conflicting_sequence", "session abc at seq 1"), row("conflict", text)] },
    );
    const { FieldGuideView } = await import("../src/views/FieldGuide");
    render(<FieldGuideView initialAgents={[]} />);
    expect((await screen.findByText(text)).closest(".fg-notice")).toHaveAttribute("role", "status");
    expect(screen.queryByText(/session abc/)).toBeNull();
  });

  it("keeps a skipped file visible among conflicting copies and lets you read every notice", async () => {
    const skipped = "Skipped, too large (over 64 MiB): projects/app/big.jsonl";
    const copies = Array.from({ length: 6 }, (_, i) => ({
      code: "conflict", message: `Not updated, conflicting messages in copy${i}.jsonl`,
    }));
    core({ consented: true, completed: true }, {
      import_diagnostics: [...copies, copies[0], { code: "limit", message: skipped }],
    });
    const { FieldGuideView } = await import("../src/views/FieldGuide");
    render(<FieldGuideView initialAgents={[]} />);
    await screen.findByText(copies[0].message);
    expect(screen.getByText(skipped)).toBeInTheDocument();
    expect(screen.getAllByText(/conflicting messages/)).toHaveLength(4);
    fireEvent.click(screen.getByRole("button", { name: "Show all 7 file notices" }));
    for (const copy of copies) expect(screen.getByText(copy.message)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Show fewer file notices" }));
    expect(screen.getAllByText(/conflicting messages/)).toHaveLength(4);
  });

  it("shows sessions left out of a database", async () => {
    const text = "Left out 3 sessions, cannot read their rows in db/sessions.db";
    const row = (code: string, message: string) => ({ source_key: "a".repeat(64), code, message, retryable: false });
    core(
      { consented: true, completed: true },
      { import_diagnostics: [row("left_out", text), row("partial", "statev2.sqlite: 4 threads are left for the next import")] },
    );
    const { FieldGuideView } = await import("../src/views/FieldGuide");
    render(<FieldGuideView initialAgents={[]} />);
    expect((await screen.findByText(text)).closest(".fg-notice")).toHaveAttribute("role", "status");
    expect(screen.queryByText(/threads are left/)).toBeNull();
  });

  it.each(["newest", "oldest"])("counts only the newest list of notices when the %s one is answered first", async (first) => {
    const text = (file: string) => `Not updated, damaged line in ${file}.jsonl`;
    const rows = (...files: string[]) =>
      files.map((file) => ({ source_key: "a".repeat(64), code: "damaged_line", message: text(file), retryable: false }));
    const answers: ((rows: unknown[]) => void)[] = [];
    core({ consented: true, completed: true }, { import_diagnostics: () => new Promise((resolve) => answers.push(resolve)) });
    const { FieldGuideView } = await import("../src/views/FieldGuide");
    render(<FieldGuideView initialAgents={[]} />);
    await waitFor(() => expect(shim!.listenerCount("import:progress")).toBeGreaterThan(0));
    await waitFor(() => expect(answers).toHaveLength(1));
    const emit = (agentId: string, phase: string, error: string | null) =>
      act(async () => shim!.emit("import:progress", { agentId, phase, sessionsImported: 0, sessionsKnown: 1, error, projects: [] }));
    const shown = () => screen.queryAllByText(/^Not updated/).map((e) => e.textContent);

    // The view opens, a run ends, and the next one finds a damaged file, before any list is there.
    await emit("", "finished", null);
    await emit("", "started", null);
    await emit("claude-code", "progress", text("live"));
    expect(answers).toHaveLength(3);
    const lists = [rows("repaired"), rows("kept"), rows("live", "kept")];
    for (const i of first === "newest" ? [2, 1, 0] : [0, 1, 2]) {
      await act(async () => answers[i](lists[i]));
      expect(shown()).toEqual(first === "newest" || i === 2 ? [text("kept"), text("live")] : []);
    }
  });

  it("combines a burst of file errors and still reads the last notice", async () => {
    const answers: ((rows: unknown[]) => void)[] = [];
    core({ consented: true, completed: true }, { import_diagnostics: () => new Promise((resolve) => answers.push(resolve)) });
    const { FieldGuideView } = await import("../src/views/FieldGuide");
    render(<FieldGuideView initialAgents={[]} />);
    await waitFor(() => expect(shim!.listenerCount("import:progress")).toBeGreaterThan(0));
    await waitFor(() => expect(answers).toHaveLength(1));
    await act(async () => answers[0]([]));
    await act(async () => {
      for (let i = 1; i <= 50; i++) {
        shim!.emit("import:progress", {
          agentId: "claude-code", phase: "progress", sessionsImported: 0, sessionsKnown: 50,
          error: `Skipped, too large: ${i}.jsonl`, projects: [],
        });
      }
    });
    expect(answers).toHaveLength(2);
    await act(async () => answers[1]([]));
    await waitFor(() => expect(answers).toHaveLength(3));
    const message = "Skipped, too large: 50.jsonl";
    await act(async () => answers[2]([{ code: "limit", message }]));
    expect(screen.getByText(message)).toBeInTheDocument();
  });

  it("opens normally when the core has no diagnostics to give", async () => {
    core({ consented: true, completed: true });
    const { FieldGuideView } = await import("../src/views/FieldGuide");
    render(<FieldGuideView initialAgents={[]} />);
    await waitFor(() => expect(commands()).toContain("import_diagnostics"));
    expect(screen.queryByText(/Skipped, too large/)).toBeNull();
  });
});

describe("damaged or newer archive (R2-REV-7)", () => {
  it("asks for free space without offering to replace the archive", async () => {
    const message = "There is not enough space to open the archive. Free up space on your Mac, then try again.";
    core({ consented: true, completed: true }, { archive_status: { ok: false, message, canMoveAside: false } });
    mount();
    expect(await screen.findByText(message)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Move it aside/ })).toBeNull();
    expect(screen.queryByText(/rename the old file/)).toBeNull();
    expect(commands()).not.toContain("archive_move_aside");
    for (const c of READS) expect(commands()).not.toContain(c);
  });

  it.each([true, false])("retries a full disk without replacing the archive, consent %s", async (consented) => {
    let opened = false;
    let attempts = 0;
    core({ consented, completed: true }, {
      archive_status: () => opened
        ? { ok: true, message: null, canMoveAside: false }
        : { ok: false, message: "Free up space on your Mac, then try again.", canMoveAside: false },
      archive_retry: () => {
        if (++attempts === 1) throw new Error("Still full");
        opened = true;
      },
    });
    mount();
    const retry = await screen.findByRole("button", { name: "Try again" });
    fireEvent.click(retry);
    expect(await screen.findByRole("alert")).toHaveTextContent("Still full");
    expect(commands()).not.toContain("services_start");
    for (const c of READS) expect(commands()).not.toContain(c);
    fireEvent.click(retry);
    await waitFor(() => expect(document.querySelector("[data-archive-problem]")).toBeNull());
    expect(attempts).toBe(2);
    expect(commands()).not.toContain("archive_move_aside");
    expect(commands().filter((c) => c === "services_start")).toHaveLength(consented ? 1 : 0);
    if (!consented) for (const c of READS) expect(commands()).not.toContain(c);
  });

  it("explains the problem instead of failing, and moves the file aside only when asked", async () => {
    let moved = false;
    core(
      { consented: true, completed: true },
      {
        archive_status: () =>
          moved ? { ok: true, message: null } : { ok: false, canMoveAside: true, message: "The archive file is damaged or is not an Armillary archive, so it could not be opened." },
        archive_move_aside: () => {
          moved = true;
          return { ok: true, message: null };
        },
      },
    );
    mount();
    expect(await screen.findByRole("heading", { name: "The archive could not be opened" })).toBeInTheDocument();
    expect(screen.getByText(/damaged or is not an Armillary archive/)).toBeInTheDocument();
    expect(commands()).not.toContain("archive_move_aside");
    for (const c of READS) expect(commands()).not.toContain(c);

    fireEvent.click(screen.getByRole("button", { name: "Move it aside and start fresh" }));
    await waitFor(() => expect(commands()).toContain("archive_move_aside"));
    // Then the app opens as usual on the new, empty archive, and the services start (consent stands).
    await waitFor(() => expect(document.querySelector("[data-view=\"orrery\"]")).not.toBeNull());
    expect(commands()).toContain("services_start");
    expect(screen.queryByRole("heading", { name: "The archive could not be opened" })).toBeNull();
  });
});
