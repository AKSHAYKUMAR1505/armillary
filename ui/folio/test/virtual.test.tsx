import { describe, expect, it, vi } from "vitest";
import { makeLongSession } from "../src/data/makeLongSession";
import { mockSessions } from "../src/data/mockSessions";
import { act, render, renderFolio, scrollTo, setViewport } from "./helpers";
import { buildBlocks } from "../src/blockify";
import { Folio } from "../src/Folio";

describe("virtualised page", () => {
  const long = makeLongSession(2000);

  it("turns virtualisation on automatically for long sessions", () => {
    const { page, scrollArea } = renderFolio(long);
    expect(page().getAttribute("data-virtualized")).toBe("true");
    expect(Number(scrollArea().getAttribute("data-total-blocks"))).toBe(2000);
  });

  it("renders only a window of the blocks", () => {
    const { rows, page } = renderFolio(long);
    const rendered = rows();
    expect(rendered.length).toBeGreaterThan(3);
    expect(rendered.length).toBeLessThanOrEqual(40);
    expect(Number(page().getAttribute("data-rendered-blocks"))).toBe(rendered.length);
    // later messages are not on the page yet
    expect(page().textContent).not.toContain("Step 1999:");
  });

  it("stays under half a second to mount", () => {
    const start = performance.now();
    renderFolio(long);
    const elapsed = performance.now() - start;
    expect(elapsed).toBeLessThan(500);
  });

  it("swaps the window when the reader scrolls", async () => {
    const { rows, scrollArea } = renderFolio(long);
    const before = rows().map((row) => row.dataset.messageIndex);
    await scrollTo(scrollArea(), 120_000);
    const after = rows().map((row) => row.dataset.messageIndex);
    expect(after).not.toEqual(before);
    expect(Number(after[0])).toBeGreaterThan(0);
    expect(after.length).toBeLessThanOrEqual(40);
    // the first block of the session has left the DOM
    expect(after).not.toContain(before[0]);
  });

  it("settles a distant hit among tall rows and keeps the reading position as pages append", async () => {
    const height = vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockReturnValue(739);
    const session = makeLongSession(300);
    const page = (count: number) => (
      <Folio {...session} messages={session.messages.slice(0, count)} expectedBlocks={300} toolCalls={[]}
        anchorSeq={session.messages[89].seq} anchorPart={{ kind: "body", index: 0 }} />
    );
    try {
      const view = render(page(100));
      const area = view.container.querySelector<HTMLElement>("[data-folio-scroll]")!;
      const target = () => view.container.querySelector<HTMLElement>("#row-89");
      expect(target()?.style.transform).toBe(`translateY(${area.scrollTop + 8}px)`);
      const position = area.scrollTop - 1200;
      await scrollTo(area, position);
      const before = target()?.style.transform;
      expect(before).toBeTruthy();
      view.rerender(page(300));
      expect(area.scrollTop).toBe(position);
      expect(target()?.style.transform).toBe(before);
    } finally {
      height.mockRestore();
    }
  });

  it.each([1, 2, 3, 4, 5, 6, 7, 8])("keeps a hit at the end of a long session in view, heights %i", async (seed) => {
    // Rows of mixed height, and a scroll position that stops at the bottom as in a browser.
    const heightOf = (index: number) => {
      const random = ((index * 7919 + seed * 104729) * 2654435761) % 1000;
      return random < 600 ? 55 + (random % 106) : 200 + ((random * 7) % 700);
    };
    const row = (element: Element) => element.closest<HTMLElement>("[id^='row-']");
    const topOf = (element: Element) => Number(/translateY\((.+)px\)/.exec(row(element)?.style.transform ?? "")?.[1]);
    const proto = HTMLElement.prototype;
    const original = proto.scrollIntoView;
    const scrolled = new WeakMap<Element, number>();
    const mocks = [
      vi.spyOn(proto, "offsetHeight", "get").mockImplementation(function (this: HTMLElement) {
        return this.id.startsWith("row-") ? heightOf(Number(this.id.slice(4))) : 0;
      }),
      vi.spyOn(Element.prototype, "clientHeight", "get").mockImplementation(function (this: Element) {
        return this.hasAttribute("data-folio-scroll") ? 800 : 0;
      }),
      vi.spyOn(Element.prototype, "scrollTop", "get").mockImplementation(function (this: Element) {
        return scrolled.get(this) ?? 0;
      }),
      vi.spyOn(Element.prototype, "scrollTop", "set").mockImplementation(function (this: Element, top: number) {
        const total = parseFloat(this.querySelector<HTMLElement>(".folio-viewport")?.style.height ?? "0");
        scrolled.set(this, Math.max(0, Math.min(top, total - 800)));
      }),
    ];
    proto.scrollIntoView = function (this: HTMLElement) {
      this.closest("[data-folio-scroll]")!.scrollTop = topOf(this);
    };
    try {
      const session = makeLongSession(200);
      for (const last of [199, 198, 100]) {
        const view = render(
          <Folio {...session} toolCalls={[]} anchorSeq={session.messages[last].seq} anchorPart={{ kind: "body", index: 0 }} />,
        );
        const area = view.container.querySelector<HTMLElement>("[data-folio-scroll]")!;
        const placed = () => topOf(area.querySelector(`#row-${last}`)!) - area.scrollTop;
        const before = placed();
        // What the browser does next: it reports the new position, and rows mount around it.
        for (let turn = 0; turn < 6; turn++) {
          await act(async () => { area.dispatchEvent(new Event("scroll")); });
        }
        expect(area.querySelector(`#row-${last}`)).not.toBeNull();
        expect(placed()).toBe(before);
        expect(before).toBeGreaterThanOrEqual(0);
        expect(before).toBeLessThan(800);
        view.unmount();
      }
    } finally {
      mocks.forEach((mock) => mock.mockRestore());
      if (original) proto.scrollIntoView = original;
      else Reflect.deleteProperty(proto, "scrollIntoView");
    }
  });

  it("decides from the expected blocks whether a paged session is windowed, and stays with it", () => {
    const session = makeLongSession(400);
    const mode = (count: number, expected: number) => (
      <Folio {...session} messages={session.messages.slice(0, count)} toolCalls={[]} expectedBlocks={expected} />
    );
    const shown = (view: ReturnType<typeof render>) =>
      view.container.querySelector(".folio-page")!.getAttribute("data-virtualized");
    const short = render(mode(30, 62));
    expect(shown(short)).toBe("false");
    short.rerender(mode(170, 170));
    expect(shown(short)).toBe("false");
    // Far more than expected: a page this long has to be windowed after all.
    short.rerender(mode(400, 400));
    expect(shown(short)).toBe("true");
    const long = render(mode(100, 300));
    expect(shown(long)).toBe("true");
    long.rerender(mode(140, 140));
    expect(shown(long)).toBe("true");
  });

  it.each([false, true])("keeps a hit through a late switch to windowing unless the reader moved (%s)", async (moved) => {
    const session = makeLongSession(400);
    const page = (count: number) => (
      <Folio {...session} messages={session.messages.slice(0, count)} toolCalls={[]} expectedBlocks={120}
        anchorSeq={session.messages[79].seq} anchorPart={{ kind: "body", index: 0 }} />
    );
    const original = HTMLElement.prototype.scrollIntoView;
    const jump = vi.fn(function (this: HTMLElement) {
      const row = this.closest<HTMLElement>("[id^=row-]")!;
      const top = /translateY\((.+)px\)/.exec(row.style.transform);
      this.closest("[data-folio-scroll]")!.scrollTop = top ? Number(top[1]) : 7900;
    });
    HTMLElement.prototype.scrollIntoView = jump;
    try {
      const view = render(page(100));
      const area = view.container.querySelector<HTMLElement>("[data-folio-scroll]")!;
      expect(area.scrollTop).toBe(7900);
      if (moved) await scrollTo(area, 1200);
      jump.mockClear();
      view.rerender(page(400));
      expect(area.querySelector(".folio-page")?.getAttribute("data-virtualized")).toBe("true");
      if (moved) {
        expect(jump).not.toHaveBeenCalled();
        expect(area.scrollTop).toBe(1200);
      } else {
        expect(jump).toHaveBeenCalled();
        expect(area.querySelector<HTMLElement>("#row-79")?.style.transform).toBe(`translateY(${area.scrollTop}px)`);
      }
    } finally {
      if (original) HTMLElement.prototype.scrollIntoView = original;
      else Reflect.deleteProperty(HTMLElement.prototype, "scrollIntoView");
    }
  });

  it("keeps the row of a margin note that was asked for while its notes hang below it", async () => {
    const session = makeLongSession(300);
    const index = buildBlocks(session.messages, session.toolCalls).marginalia.findIndex((note) => note.anchorIndex! > 100);
    const { container } = render(<Folio {...session} anchorSeq={200} anchorPart={{ kind: "note", index }} />);
    const row = container.querySelector<HTMLElement>("[data-current='true']")!;
    const area = container.querySelector<HTMLElement>("[data-folio-scroll]")!;
    expect(row.querySelector("[data-marginalia]")).not.toBeNull();
    await scrollTo(area, area.scrollTop + 3000);
    expect(container.querySelector(`#${row.id}`)).toBe(row);
    expect(row.querySelector("[data-marginalia]")).not.toBeNull();
    // So do the rows whose notes push it down.
    expect(container.querySelector(`#row-${Number(row.dataset.messageIndex) - 5}`)).not.toBeNull();
    // Other rows still leave the page.
    expect(container.querySelector(`#row-${Number(row.dataset.messageIndex) - 6}`)).toBeNull();
    expect(container.querySelector(`#row-${Number(row.dataset.messageIndex) + 1}`)).toBeNull();
  });

  it("abandons an unmounted search target when the reader scrolls away", async () => {
    // No viewport yet. The first row only mounts when the reader returns to the top.
    const session = makeLongSession(200);
    session.messages[0].text = "Heading\n\nSelected paragraph";
    const original = HTMLElement.prototype.scrollIntoView;
    const jump = vi.fn();
    HTMLElement.prototype.scrollIntoView = jump;
    try {
      const { container } = render(
        <Folio {...session} anchorSeq={1} anchorPart={{ kind: "body", index: 0 }}
          defaultViewportHeight={0} overscan={0} />,
      );
      const area = container.querySelector<HTMLElement>("[data-folio-scroll]")!;
      expect(container.querySelector("#row-0")).toBeNull();
      setViewport(area, 800);
      await scrollTo(area, 12_000);
      expect(container.querySelector("#row-100")).not.toBeNull();
      await scrollTo(area, 0);
      expect(container.querySelector("#row-0")).not.toBeNull();
      expect(jump).not.toHaveBeenCalled();
    } finally {
      if (original) HTMLElement.prototype.scrollIntoView = original;
      else Reflect.deleteProperty(HTMLElement.prototype, "scrollIntoView");
    }
  });

  it("shows the whole document when the session is short", () => {
    const { rows, page } = renderFolio(mockSessions.refactor);
    expect(page().getAttribute("data-virtualized")).toBe("false");
    expect(rows()).toHaveLength(mockSessions.refactor.messages.length);
  });

  it("lets the reader force a plain page", () => {
    const { page, rows } = renderFolio(makeLongSession(30), { virtualize: false });
    expect(page().getAttribute("data-virtualized")).toBe("false");
    expect(rows()).toHaveLength(30);
  });

  it("keeps marginalia inside their row while virtualised", async () => {
    const { rows, scrollArea } = renderFolio(long);
    await scrollTo(scrollArea(), 40_000);
    for (const row of rows()) {
      for (const note of row.querySelectorAll("[data-marginalia]")) {
        expect(Number(note.getAttribute("data-anchor-seq"))).toBe(Number(row.dataset.seq));
      }
    }
  });
});
