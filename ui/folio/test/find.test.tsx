import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Folio } from "../src";
import { mockSessions } from "../src/data/mockSessions";
import { findInput, render, renderFolio, screen, user } from "./helpers";

function status() {
  return screen.getByRole("status", { name: /matches/i });
}

function total() {
  return Number(status().textContent?.split(" of ")[1]);
}

const toolOnly = {
  ...mockSessions.refactor,
  messages: [],
  toolCalls: [
    {
      session_id: mockSessions.refactor.session.id,
      seq: 1,
      name: "search_code",
      input_summary: "tool-only-needle",
      result_summary: "finished",
      files: [],
      status: "ok" as const,
    },
  ],
};

describe("find in session", () => {
  it("keeps hits separate for two tools and diffs in the same message", async () => {
    const source = mockSessions.refactor;
    const toolCalls = ["needle", "absent"].map((word) => ({
      session_id: source.session.id, seq: 2, name: "Edit", input_summary: word,
      result_summary: "", files: [], edits: [{ path: word + ".ts", diff: "+" + word }],
    }));
    const { page } = renderFolio({ ...source, toolCalls });
    await user.type(findInput(), "needle");
    expect(total()).toBe(2);
    expect(Array.from(page().querySelectorAll("mark"), (mark) => mark.textContent)).toEqual(["needle", "needle"]);
    expect(page().querySelectorAll("[data-diff-for]")).toHaveLength(1);
  });

  it("counts matches across the whole session", async () => {
    const { page } = renderFolio(mockSessions.refactor);
    await user.type(findInput(), "adapter");
    expect(status().textContent).toMatch(/^\d+ of \d+$/);
    expect(total()).toBeGreaterThan(3);
    expect(status().textContent).toBe(`1 of ${total()}`);
    expect(page().querySelectorAll("[data-find-match]")).toHaveLength(total());
    expect(page().querySelector("[data-find-match='active']")).not.toBeNull();
  });

  it("highlights every occurrence inside a block", async () => {
    const { page } = renderFolio(mockSessions.refactor);
    await user.type(findInput(), "pending");
    const marks = page().querySelectorAll("[data-find-match]");
    expect(marks.length).toBeGreaterThan(1);
    for (const mark of marks) expect(mark.tagName).toBe("MARK");
  });

  it("walks matches with next and previous, wrapping around", async () => {
    const { page } = renderFolio(mockSessions.refactor);
    await user.type(findInput(), "gateway");
    expect(total()).toBeGreaterThan(2);
    expect(status().textContent).toBe(`1 of ${total()}`);
    expect(page().querySelectorAll("[data-find-match]")).toHaveLength(total());

    const next = screen.getByRole("button", { name: /next match/i });
    const previous = screen.getByRole("button", { name: /previous match/i });
    const first = page().querySelector("[data-find-match='active']")!.textContent;
    expect(first).toBe("gateway");

    await user.click(next);
    expect(status().textContent).toBe(`2 of ${total()}`);
    expect(page().querySelector("[data-find-match='active']")!.textContent).toBe(first);

    for (let step = 2; step < total(); step++) await user.click(next);
    expect(status().textContent).toBe(`${total()} of ${total()}`);

    await user.click(next);
    expect(status().textContent).toBe(`1 of ${total()}`);
    await user.click(previous);
    expect(status().textContent).toBe(`${total()} of ${total()}`);
  });

  it("reports no matches and leaves the page intact", async () => {
    const { page } = renderFolio(mockSessions.refactor);
    await user.type(findInput(), "zebrafish");
    expect(status().textContent).toBe("0 of 0");
    expect(page().querySelectorAll("[data-find-match]")).toHaveLength(0);
    expect(page().textContent).toContain("I will do this in three steps.");
  });

  it("clears the query and its marks", async () => {
    const { page } = renderFolio(mockSessions.refactor);
    await user.type(findInput(), "adapter");
    await user.click(screen.getByRole("button", { name: /clear find/i }));
    expect(findInput().value).toBe("");
    expect(page().querySelectorAll("[data-find-match]")).toHaveLength(0);
    expect(status().textContent).toBe("0 of 0");
  });

  it("is case insensitive", async () => {
    const { page } = renderFolio(mockSessions.refactor);
    await user.type(findInput(), "adapter");
    const lower = total();
    await user.click(screen.getByRole("button", { name: /clear find/i }));
    await user.type(findInput(), "Adapter");
    expect(total()).toBeGreaterThan(0);
    expect(total()).toBe(lower);
    expect(page().querySelectorAll("[data-find-match]")).toHaveLength(lower);
  });

  function renderReply(text: string) {
    const source = mockSessions.refactor;
    const { page } = renderFolio({
      ...source,
      messages: [{ ...source.messages[1], text }],
      toolCalls: [],
    });
    const body = () => page().querySelector(".folio-reply p")!;
    const marks = () => [...body().querySelectorAll("mark")].map((mark) => mark.textContent);
    return { body, marks };
  }

  it("highlights the original letters after lowercase expansions and navigates in reading order", async () => {
    const text = "İstanbul train. İzmir TRAIN.";
    const { body, marks } = renderReply(text);
    await user.type(findInput(), "train");
    expect(total()).toBe(2);
    expect(marks()).toEqual(["train", "TRAIN"]);
    expect(body().textContent).toBe(text);
    expect(body().querySelector("[data-find-match='active']")?.textContent).toBe("train");
    await user.click(screen.getByRole("button", { name: /next match/i }));
    expect(status().textContent).toBe("2 of 2");
    expect(body().querySelector("[data-find-match='active']")?.textContent).toBe("TRAIN");
    await user.click(screen.getByRole("button", { name: /previous match/i }));
    expect(status().textContent).toBe("1 of 2");
    expect(body().querySelector("[data-find-match='active']")?.textContent).toBe("train");
    expect(body().textContent).toBe(text);
  });

  it.each([
    ["İstanbul train. İzmir TRAIN.", "İ", ["İ", "İ"]],
    ["İstanbul train. İzmir TRAIN.", ".", [".", "."]],
    ["😀İİ train", "train", ["train"]],
    ["I\u0307 İ", "İ", ["I\u0307", "İ"]],
    ["ΟΣ İ", "ος", ["ΟΣ"]],
    ["İ aaaa", "aa", ["aa", "aa"]],
    ["İİİ", "\u0307i", ["İİ"]],
  ])("preserves literal, nonoverlapping marks in %s for %s", async (text, query, expected) => {
    const { body, marks } = renderReply(text);
    await user.type(findInput(), query);
    expect(total()).toBe(expected.length);
    expect(marks()).toEqual(expected);
    expect(body().textContent).toBe(text);
  });

  it("searches marginal notes as well as the body", async () => {
    const { page } = renderFolio(mockSessions.refactor);
    await user.type(findInput(), "npm test");
    const marks = [...page().querySelectorAll("[data-find-match]")];
    expect(marks.length).toBeGreaterThan(1);
    expect(marks.some((mark) => mark.closest("[data-marginalia]"))).toBe(true);
  });

  it("searches tool notes when the session has no body blocks", async () => {
    const { page } = renderFolio(toolOnly);
    expect(page().textContent).toContain("tool-only-needle");
    await user.type(findInput(), "tool-only-needle");
    expect(total()).toBe(1);
    expect(page().querySelector("[data-find-match]")?.textContent).toBe("tool-only-needle");
  });

  it("keeps tool-only notes in sequence when marginalia is off without adding contents entries", () => {
    const { page } = renderFolio({
      ...toolOnly,
      toolCalls: [
        { ...toolOnly.toolCalls[0], seq: 9, input_summary: "Second activity" },
        { ...toolOnly.toolCalls[0], seq: 4, input_summary: "First activity" },
      ],
    }, { marginalia: false });
    const notes = [...page().querySelectorAll("[data-marginalia]")];
    expect(notes).toHaveLength(2);
    expect(notes[0]).toHaveTextContent("First activity");
    expect(notes[1]).toHaveTextContent("Second activity");
    expect(screen.queryByRole("listitem")).not.toBeInTheDocument();
  });

  it("scrolls to each matching note instead of the tool-only row", async () => {
    const original = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollIntoView");
    const scroll = vi.fn();
    Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { configurable: true, value: scroll });
    try {
      const { page } = renderFolio({
        ...toolOnly,
        toolCalls: [
          { ...toolOnly.toolCalls[0], input_summary: "First needle" },
          { ...toolOnly.toolCalls[0], seq: 2, input_summary: "Second needle" },
        ],
      });
      await user.type(findInput(), "needle");
      expect(status().textContent).toBe("1 of 2");
      const notes = [...page().querySelectorAll("[data-marginalia]")];
      expect(scroll.mock.contexts.at(-1)).toBe(notes[0].querySelector("[data-find-match='active']"));
      await user.click(screen.getByRole("button", { name: /next match/i }));
      expect(status().textContent).toBe("2 of 2");
      expect(scroll.mock.contexts.at(-1)).toBe(notes[1].querySelector("[data-find-match='active']"));
    } finally {
      if (original) Object.defineProperty(HTMLElement.prototype, "scrollIntoView", original);
      else Reflect.deleteProperty(HTMLElement.prototype, "scrollIntoView");
    }
  });

  it("continues to hide marginalia in a session with body messages", () => {
    const { page } = renderFolio({ ...mockSessions.refactor, toolCalls: toolOnly.toolCalls }, { marginalia: false });
    expect(page().querySelector("[data-marginalia]")).toBeNull();
    expect(page().querySelector("[data-message-index]")).not.toBeNull();
  });

  describe("explicit jumps in tool-only sessions", () => {
    const scroll = vi.fn();
    let original: PropertyDescriptor | undefined;

    beforeEach(() => {
      original = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollIntoView");
      Object.defineProperty(HTMLElement.prototype, "scrollIntoView", { configurable: true, value: scroll });
      scroll.mockClear();
    });

    afterEach(() => {
      if (original) Object.defineProperty(HTMLElement.prototype, "scrollIntoView", original);
      else Reflect.deleteProperty(HTMLElement.prototype, "scrollIntoView");
    });

    it("scrolls on both Enter presses when there is just one match", async () => {
      const { page } = renderFolio(toolOnly);
      await user.type(findInput(), "tool-only-needle");
      expect(status()).toHaveTextContent("1 of 1");
      const match = page().querySelector("[data-find-match='active']");
      scroll.mockClear();
      await user.keyboard("{Enter}{Enter}");
      expect(scroll).toHaveBeenCalledTimes(2);
      expect(scroll.mock.contexts).toEqual([match, match]);
    });

    it("does not scroll when a later page adds nonmatching notes", async () => {
      const { rerender } = render(<Folio {...toolOnly} />);
      await user.type(findInput(), "tool-only-needle");
      expect(status()).toHaveTextContent("1 of 1");
      scroll.mockClear();
      const later = { ...toolOnly.toolCalls[0], seq: 2, input_summary: "Later activity" };
      rerender(<Folio {...toolOnly} toolCalls={[...toolOnly.toolCalls, later]} />);
      expect(screen.getByText("Later activity")).toBeVisible();
      expect(status()).toHaveTextContent("1 of 1");
      expect(scroll).not.toHaveBeenCalled();
    });
  });

  it("jumps the virtualised page to the match block", async () => {
    const { makeLongSession } = await import("../src/data/makeLongSession");
    const { rows, scrollArea } = renderFolio(makeLongSession(600));
    await user.type(findInput(), "Step 480");
    await user.click(screen.getByRole("button", { name: /next match/i }));
    expect(scrollArea().scrollTop).toBeGreaterThan(0);
    expect(rows().some((row) => row.textContent?.includes("Step 480"))).toBe(true);
  });
});
