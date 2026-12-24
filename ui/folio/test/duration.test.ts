import { describe, expect, it } from "vitest";
import { formatDuration } from "../src/export";

describe("formatDuration", () => {
  it("reads honestly for a very short session", () => {
    expect(formatDuration(0, 20_000)).toBe("less than 1 min");
  });

  it("drops the trailing 0 min on round hours", () => {
    expect(formatDuration(0, 3_600_000)).toBe("1 h");
    expect(formatDuration(0, 7_200_000)).toBe("2 h");
  });

  it("keeps other lengths as before", () => {
    expect(formatDuration(0, 41 * 60_000)).toBe("41 min");
    expect(formatDuration(0, 72 * 60_000)).toBe("1 h 12 min");
  });
});
