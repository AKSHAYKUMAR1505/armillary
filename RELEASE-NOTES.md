# Armillary 0.1.2: release notes

Version from `app/src-tauri/tauri.conf.json` (`version` 0.1.2, bundle identifier `com.armillary.app`, product name "Armillary"). This is an early release: builds are unsigned, and macOS downloads are available as `Armillary-0.1.2.dmg` and `Armillary-0.1.2.app.zip` from the [v0.1.2 release](https://github.com/draarivpatel-ui/armillary/releases/tag/v0.1.2).

macOS only. The build produces an unsigned `Armillary.app` (about 16 MB). It is not signed with an Apple Developer ID and not notarized, so macOS needs the one-time "Open Anyway" step described in README.md.

## Changed after 0.1.2 (not released yet)

- **A replaced history file with the same messages is imported again.** When a history file was replaced by a new file, by a backup or by an agent that saves a new file and renames it, sessions of Aider, Antigravity CLI, Factory Droid, Gemini CLI, GitHub Copilot CLI, Kimi Code CLI, Open Interpreter and Qwen Code stopped being imported for good, also when nothing in them had changed.
- **Forked Codex sessions are imported.** Codex copies the history of the first session into the file of a fork, with the header of the first session. Such a file was refused as "multiple native sessions". It is imported now, under the fork's own id.
- **Codex and GitHub Copilot CLI sessions have their messages.** The importers looked for the messages in a place where these two agents do not write them, so a session came in empty. Codex sessions now also have their tool calls, the results and the model; Copilot CLI sessions have the results of tool calls. Sessions that were already imported are filled in at the next import. Copilot CLI does not write the tokens of a reply to its session file, so its sessions have no token count.
- **A message that is in a history twice is imported once.** Gemini CLI saves a reply again each time it changes, for example when a tool finishes. Each version came in as its own message, with its own tokens. Now the last version counts, in its first place, and a Gemini CLI session also has its model. A Gemini CLI session with an attached file, and a Claude Code, iFlow or Qoder session with a line that was written twice, are no longer refused.
- **iFlow and Qoder tokens are counted once.** A reply that is written as several lines counted once per line, as it did in Claude Code before 0.1.2.
- **One history that cannot be stored does not stop the others.** When the archive refused one session, the import of that agent ended there, and all its later sessions were missing without a word. They are imported now, and the refused one is listed.
- **A moved or copied history keeps working.** After a history folder was copied, the import of Amp, Claude Code, Codex, iFlow and Qoder stopped at every run. After a move, the new messages of a session were refused for good in the agents whose messages have no id. The session is now kept from the file that has the most of it. Tokens that only the other file counted stay in its total.
- **A half-written file takes nothing away.** When an agent was read while it wrote, a Kimi Code session could lose its messages until the file was whole again, and a Roo Code or Kilo Code task got the messages of another file and was refused from then on. Sessions now stay as they were.
- **Antigravity CLI sessions grow.** New messages of a conversation were not imported as long as Antigravity's list of prompts stayed the same, and its title and start came from the last prompt instead of the first. Each conversation is now read on its own.
- **Kimi Code tool calls keep their order,** and a session with several of them in a row is no longer refused at the second import.
- **A clock that was set back does not refuse a session.** An end before the start is left out instead. A running token total, as in Codex, is the last one in the file, also when the clock says otherwise.
- **A history from a backup keeps its last token count.** Codex writes the tokens after the messages. When the file was replaced by a backup that ended between the two, the total went down.
- **Two copies of Armillary can run at once.** When both imported, one could stop with "database is locked", and two first starts at the same moment could fail with "table agents already exists". They wait for each other now.
- **OpenCode 2 and complete OpenCode tools.** OpenCode 2 keeps its sessions in new tables, and Armillary went on reading the old ones, which no longer change. A session from before the update keeps the messages it had, also the summaries and tool results that OpenCode 2 does not copy, and new summaries are imported too. Tool calls of both versions came in as "unknown" without input or result; they have all three now.
- **Goose sessions have times and tools.** Goose stores its times without a time zone, so a session had no start and its messages no time. Tool calls and their results were empty messages.
- **Qwen Code sessions have their messages.** Qwen Code writes messages in the format of the Gemini API, which was not read, so its sessions came in empty.
- **Aider sessions start at the right time.** Aider writes the local time of the computer. It was read as UTC, so a session was some hours off and could be on the wrong day.
- **A Claude Code subagent does not take the place of its session.** Claude Code 2.0 kept the transcript of a subagent beside the one of its session and under the same id. The one that sorted first was imported and the other refused, which could be the real session. A subagent is a session of its own now, below the one that started it. Sessions that were taken for each other are put right at the next import. The wrong entry goes away only when the right one has every message of it, otherwise both stay.
- **A damaged database is reported.** The history database of Crush, Cursor CLI, Goose, Hermes Agent CLI or OpenCode could be damaged, and the import said nothing.

## What changed since 0.1.1

- **Claude Code tokens are counted once.** Claude Code writes one reply as several lines and repeats the reply's token count on each of them. 0.1.1 added up every line, so totals were too high. A reply now counts once. Totals already in your archive are corrected on the next import, for transcripts that are still on disk.
- **Sessions that were cut off are imported.** When an agent is stopped while it writes, the last line of its transcript can end in the middle. 0.1.1 skipped such a session completely. The lines before the cut are imported now.
- **Replaced transcripts keep their tokens.** When an agent replaces a transcript with a new file, replies that are only in the old file stay in the total, also while the new file grows. This works only while no line of the new file holds a different message than the archive has for that line (see Known limits). Importing the same replaced file a second time no longer fails.
- **Search follows the page.** The arrow keys move through search results in the order you see them. Thanks to @KaranDev316 (#26).
- **The calendar stays reachable.** One day can always be reached with Tab, also after you change the month. Thanks to @KaranDev316 (#27).
- **A failed search says so.** It clears the old results and shows a message. Thanks to @KaranDev316 (#28).
- **The archive has one new table.** An archive from 0.1.1 or earlier opens with its content unchanged. An older version of the app cannot open an archive that 0.1.2 has opened. It says so and offers to move the archive aside.

## What is in 0.1.2

- **The first run, "the observatory opens".** A WebGL2 title sequence: night falls, an armillary sphere assembles ring by ring, a consent plaque lists what Armillary reads and never does, each agent it finds ignites as a star while its history imports, constellations form around your projects, and the view hands over to the Orrery. Driven by the real detection and import. Skip with Escape. Replay any time from the rail. Nothing is scanned until you consent.
- **Seven views:** Orrery (live sessions as planets around project suns, with a "needs you" state), Almanac (history by day), Folio (a session read as a parchment document), Field Guide (80 built-in agents, with where each keeps its data and how much Armillary can do), Switchboard (MCP servers and rules files side by side, read-only), Launchpad (start a command-line agent or a shell in an embedded terminal in a project), Search (one full-text search over every imported session).
- **History import for 22 agents:** Aider, Amp, Antigravity CLI, Claude Code, Cline, Continue, Crush, Cursor CLI, Factory Droid, Gemini CLI, GitHub Copilot CLI, Goose, Hermes Agent CLI, iFlow CLI, Kilo Code, Kimi Code CLI, Open Interpreter, OpenAI Codex CLI, OpenCode, Qoder CLI, Qwen Code, Roo Code. The other 58 catalogue entries are detected, not imported.
- **One private archive** (SQLite with full-text search) in the app's data folder, owner-only permissions, imports that do not overwrite newer complete history with an incomplete read, and a shared data contract (`crates/model/CONTRACT.md`, namespace `armillary.cf.v1`) between importers, archive and interface.
- **Two themes:** night, and the light "Day almanac".
- **Privacy by construction:** consent before any read, checked in the core for every command that reads agent folders, with a clear "not given access" state after Not now; credential files never opened, also through links; links that leave an agent's folder or project not followed; read-only access to agent files; a content security policy that allows connections only to the app itself; no network calls, telemetry or update check in the app. Details and caveats: PRIVACY.md.
- **Delete archive and reset** in the rail stops the watcher, the live detector and any import (a running live-detector pass and an import that is about to start stop immediately; a file already being read finishes and nothing new is read), then removes the archive (with any copies kept by "Move it aside"), the first-run choice and the app's local storage after a confirmation. A damaged archive, or one from a newer version, is explained with a way to move it aside instead of stopping the launch.
- **Safer launching:** the Launchpad only starts agents from an allow-list or a plain shell, with a resolved executable path, and ends every terminal when the app quits. Generic program names (for example `zero`, `happy`, `jan`) are not reported as installed agents without corroborating evidence.

## Known limits

- **Not externally audited.** Internal safety reviews found consent, link, export and deletion problems that this version fixes; no independent third-party audit has been done.
- **No export yet.** Export of a session to Markdown or HTML (with a Redact pass) is planned; it is switched off in 0.1.2 because saving the file was not finished.
- **64 MiB and 250,000 records per file.** Each history file, and each SQLite database or write-ahead log, is read whole and skipped above 64 MiB or 250,000 records, for every imported agent; the Field Guide shows "Skipped, too large" with the limit and the file's name. Very long sessions in one file are not imported. For Roo Code, Kilo Code and Cline, whose conversation spans several files, a task whose conversation file is too large can appear with fewer messages.
- **Not now, a later decline and Delete archive and reset.** Choosing "Not now", declining on a Replay, or choosing Delete archive and reset stops the watcher, the live detector and any import: a running live-detector pass and an import that is about to start stop immediately; a file already being read finishes and nothing new is read. After "Not now" or a later decline, sessions imported earlier stay in the archive (and in the Almanac, Folio and Search) until Delete archive and reset.
- **The archive keeps deleted transcripts.** When an agent deletes or prunes its own transcript, the archive keeps its copy until you use Delete archive and reset. There is no per-session delete.
- **Claude Code token totals.** Totals for sessions whose transcript is no longer on disk stay as an earlier version counted them, which can be too high. Output totals can be a little low, because Claude Code describes that number in its transcripts as a placeholder.
- **PDF attachments.** A Claude Code session that has a PDF attached is not imported yet.
- **Rewritten transcripts.** If a line of the new file holds a different message than before, because a message moved or another one took its place, Armillary keeps what it had for that session and does not import the new file. 0.1.1 did the same.
- **Verified on sample data.** The built app was run end to end on a synthetic home folder (an invented developer and five invented projects). It has had little exercise against real agent folders.
- **Importer fidelity.** The importers were tested against synthetic files shaped like each agent's real layout, not against every real release. Known gaps: Codex failures and plan updates are not mapped; Cursor CLI and Amp import tool calls but not their results; Aider and Amp sessions have no project; Cursor CLI times are the chat's creation time. Full list: `demo/dataset/README.md`.
- **"Needs you"** appears only from an agent's own waiting signal; otherwise a session shows as working, idle or unknown.
- **Windows and Linux are not supported in 0.1.** Windows history reads fail closed by design.
- **Switchboard is read-only.** Copying a server or rule between agents (with a diff preview and backup) is planned for 0.2. Chorus and Relay are not built.
- **The archive is not encrypted** and holds a copy of the imported transcripts. A secret that was typed into a transcript is copied with it.
- **Sample-data mark.** When the interface runs on the built-in presentation snapshot (the browser build with `?presentation=1`, as in the screenshots), the rail shows a small "Sample data" mark.
- The code is MIT licensed (see LICENSE).

## Tests

Run `tools/test-all.sh` to run every suite (the Rust workspace, the Tauri app crate and vitest in app, design, ui/orrery, ui/folio and ui/firstrun) and print one total.
