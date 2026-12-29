import { expect, it } from "vitest";
import { mockSessions } from "../src/data/mockSessions";
import { parseUnifiedDiff } from "../src/diff";
import { renderFolio, screen, user } from "./helpers";

it("counts a removed SQL comment and numbers the next context line", () => {
  const diff = ["--- a/rules.sql", "+++ b/rules.sql", "@@ -10,2 +10 @@", "--- old rule", " SELECT 1;"].join("\n");
  const parsed = parseUnifiedDiff(diff);
  expect(parsed.oldPath).toBe("a/rules.sql");
  expect(parsed.deletions).toBe(1);
  expect(parsed.hunks[0].lines).toEqual([
    { kind: "del", text: "-- old rule", oldLine: 10, newLine: null },
    { kind: "ctx", text: "SELECT 1;", oldLine: 11, newLine: 10 },
  ]);
});

it("counts an added line beginning with plus signs and keeps the next line number", () => {
  const diff = ["--- a/rules.txt", "+++ b/rules.txt", "@@ -20 +20,2 @@", "+++ new rule", " keep"].join("\n");
  const parsed = parseUnifiedDiff(diff);
  expect(parsed.newPath).toBe("b/rules.txt");
  expect(parsed.additions).toBe(1);
  expect(parsed.hunks[0].lines).toEqual([
    { kind: "add", text: "++ new rule", oldLine: null, newLine: 20 },
    { kind: "ctx", text: "keep", oldLine: 20, newLine: 21 },
  ]);
});

it("renders both files when new headers follow a completed hunk", async () => {
  const diff = [
    "--- a/rules.sql", "+++ b/rules.sql", "@@ -1 +0,0 @@", "--- retired rule",
    "\\ No newline at end of file",
    "--- a/rules.txt", "+++ b/rules.txt", "@@ -0,0 +1 @@", "+++ new rule",
  ].join("\n");
  const parsed = parseUnifiedDiff(diff);
  expect(parsed.lines.filter((line) => line.kind === "header").map((line) => line.text)).toEqual([
    "--- a/rules.sql", "+++ b/rules.sql", "--- a/rules.txt", "+++ b/rules.txt",
  ]);
  const session = mockSessions.refactor;
  const { page } = renderFolio({
    ...session,
    toolCalls: [{ ...session.toolCalls[0], edits: [{ path: "rules.sql", diff }] }],
  });
  const toggle = screen.getByRole("button", { name: /diff for rules\.sql/i });
  expect(toggle).toHaveTextContent("+1 -1");
  await user.click(toggle);
  expect(page().querySelector(".diff-line--del")).toHaveTextContent("--- retired rule");
  expect(page().querySelector(".diff-line--add")).toHaveTextContent("+++ new rule");
});
