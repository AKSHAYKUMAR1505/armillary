#!/usr/bin/env python3
"""Write the synthetic T3 Code data folder at fixtures/t3-code/userdata again.

All names, paths, titles and message texts are invented, and so is the key in settings.json, which
must never turn up in the archive. The tables follow, in https://github.com/pingdotgg/t3code (MIT),
apps/server/src/persistence/Migrations/055_OrchestrationV2.ts and OrchestrationV2/Foundation.ts, the
payloads packages/contracts/src/orchestrationV2.ts, and settings.json
packages/contracts/src/acpRegistry.ts.

Usage: python3 fixtures/t3-code/make_fixture.py
"""
import json
import os
import sqlite3

HERE = os.path.dirname(os.path.abspath(__file__))
USERDATA = os.path.join(HERE, "userdata")

SCHEMA = """
CREATE TABLE projection_projects (
    project_id TEXT PRIMARY KEY, title TEXT NOT NULL, workspace_root TEXT NOT NULL,
    default_model TEXT, scripts_json TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL, updated_at TEXT NOT NULL, deleted_at TEXT
);
CREATE TABLE orchestration_v2_projection_threads (
    thread_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT NOT NULL,
    default_provider TEXT NOT NULL, runtime_mode TEXT NOT NULL, interaction_mode TEXT NOT NULL,
    active_provider_thread_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
    archived_at TEXT, deleted_at TEXT, payload_json TEXT NOT NULL, provider_instance_id TEXT
);
CREATE TABLE orchestration_v2_projection_provider_threads (
    provider_thread_id TEXT PRIMARY KEY, thread_id TEXT, owner_node_id TEXT, provider TEXT NOT NULL,
    provider_session_id TEXT, status TEXT NOT NULL, first_run_ordinal INTEGER, last_run_ordinal INTEGER,
    updated_at TEXT NOT NULL, payload_json TEXT NOT NULL, driver TEXT, provider_instance_id TEXT
);
CREATE TABLE orchestration_v2_projection_runs (
    run_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, ordinal INTEGER NOT NULL, provider TEXT NOT NULL,
    provider_thread_id TEXT, status TEXT NOT NULL, requested_at TEXT NOT NULL, completed_at TEXT,
    payload_json TEXT NOT NULL, provider_instance_id TEXT
);
CREATE TABLE orchestration_v2_projection_turn_items (
    turn_item_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, run_id TEXT, node_id TEXT,
    provider_thread_id TEXT, provider_turn_id TEXT, parent_item_id TEXT, ordinal INTEGER NOT NULL,
    type TEXT NOT NULL, status TEXT NOT NULL, updated_at TEXT NOT NULL, payload_json TEXT NOT NULL
);
CREATE INDEX orchestration_v2_projection_provider_threads_thread_idx
    ON orchestration_v2_projection_provider_threads (thread_id);
CREATE INDEX orchestration_v2_projection_runs_thread_ordinal_idx
    ON orchestration_v2_projection_runs (thread_id, ordinal);
CREATE INDEX orchestration_v2_projection_turn_items_thread_ordinal_idx
    ON orchestration_v2_projection_turn_items (thread_id, ordinal, turn_item_id);
"""

# A registry agent is named only here: the database has the instance id and "acpRegistry".
SETTINGS = {
    "providerInstances": {
        "acpRegistry_devin": {
            "driver": "acpRegistry",
            "displayName": "Devin",
            "environment": [{"name": "INVENTED_API_KEY", "value": "invented-secret-value", "sensitive": True}],
            "config": {"source": "registry", "agentId": "devin"},
        },
        "acpRegistry_factory_droid": {
            "driver": "acpRegistry",
            "displayName": "Factory Droid",
            "config": {"agentId": "factory-droid"},
        },
    }
}


def add_thread(conn, number, title, driver, instance, model, items, deleted_at=None):
    thread, run, agent_thread = f"thread-{number}", f"run-{number}", f"pt-{number}"
    created, updated = f"2026-10-1{number}T09:00:00.000Z", f"2026-10-1{number}T10:30:00.000Z"
    selection = {"instanceId": instance, "model": model}
    conn.execute(
        "INSERT INTO orchestration_v2_projection_threads VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
        (thread, "proj-1", title, driver, "full-access", "default", agent_thread, created, updated, None,
         deleted_at, json.dumps({
             "id": thread, "createdBy": "user", "creationSource": "web", "projectId": "proj-1",
             "title": title, "providerInstanceId": instance, "modelSelection": selection,
             "runtimeMode": "full-access", "interactionMode": "default", "branch": None,
             "worktreePath": None, "activeProviderThreadId": agent_thread, "historyOrigin": "native",
             "lineage": {"parentThreadId": None, "relationshipToParent": None, "rootThreadId": thread},
             "forkedFrom": None, "createdAt": created, "updatedAt": updated, "archivedAt": None,
             "deletedAt": deleted_at,
         }), instance),
    )
    conn.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
        (agent_thread, thread, None, driver, None, "idle", 1, 1, updated, json.dumps({
            "id": agent_thread, "driver": driver, "providerInstanceId": instance, "providerSessionId": None,
            "appThreadId": thread, "ownerNodeId": None,
            "nativeThreadRef": {"driver": driver, "nativeId": f"native-{number}", "strength": "strong"},
            "status": "idle", "createdAt": created, "updatedAt": updated,
        }), driver, instance),
    )
    conn.execute(
        "INSERT INTO orchestration_v2_projection_runs VALUES (?,?,?,?,?,?,?,?,?,?)",
        (run, thread, 1, driver, agent_thread, "completed", created, updated, json.dumps({
            "id": run, "threadId": thread, "ordinal": 1, "providerInstanceId": instance,
            "modelSelection": selection, "providerThreadId": agent_thread, "status": "completed",
            "requestedAt": created, "startedAt": created, "completedAt": updated,
        }), instance),
    )
    for ordinal, (minute, kind, content) in enumerate(items, 1):
        item = f"item-{number}-{ordinal}"
        at = f"2026-10-1{number}T{9 + minute // 60:02}:{minute % 60:02}:00.000Z"
        conn.execute(
            "INSERT INTO orchestration_v2_projection_turn_items VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
            (item, thread, run, f"node-{ordinal}", agent_thread, None, None, ordinal, kind, "completed", at,
             json.dumps({
                 "id": item, "threadId": thread, "runId": run, "nodeId": f"node-{ordinal}",
                 "providerThreadId": agent_thread, "providerTurnId": None, "nativeItemRef": None,
                 "parentItemId": None, "ordinal": ordinal, "status": "completed", "title": None,
                 "startedAt": at, "completedAt": at, "updatedAt": at, "type": kind, **content,
             })),
        )


def user(message, text):
    return ("user_message", {"createdBy": "user", "creationSource": "web", "messageId": message,
                             "inputIntent": "turn_start", "text": text, "attachments": []})


def main():
    os.makedirs(USERDATA, exist_ok=True)
    database = os.path.join(USERDATA, "statev2.sqlite")
    if os.path.exists(database):
        os.remove(database)
    with open(os.path.join(USERDATA, "settings.json"), "w") as f:
        json.dump(SETTINGS, f, indent=2)
        f.write("\n")

    conn = sqlite3.connect(database)
    conn.executescript(SCHEMA)
    conn.execute(
        "INSERT INTO projection_projects VALUES (?,?,?,?,?,?,?,?)",
        ("proj-1", "web-app", "/Users/developer/code/web-app", None, "[]",
         "2026-10-01T00:00:00.000Z", "2026-10-12T10:30:00.000Z", None),
    )
    # Devin through the registry: read, because Armillary has no importer for Devin.
    add_thread(conn, 1, "Fix the login redirect", "acpRegistry", "acpRegistry_devin", "devin-2.0", [
        (0, *user("msg-1", "The login page redirects to a 404 after sign-in. Fix it.")),
        (5, "assistant_message", {"messageId": "msg-2", "streaming": False,
                                  "text": "I will check the auth callback route."}),
        # Not read.
        (6, "reasoning", {"text": "The callback URL might be wrong.", "streaming": False}),
        (10, "command_execution", {
            "input": "cat src/auth/callback.ts", "description": "Read the auth callback route",
            "output": "export function callback() { return redirect('/dashboard'); }", "exitCode": 0}),
        (30, "file_change", {
            "fileName": "src/auth/callback.ts", "operation": "edit", "additions": 1, "deletions": 1,
            "oldStr": "redirect('/dashboard')", "newStr": "redirect('/home')"}),
        (90, "assistant_message", {"messageId": "msg-3", "streaming": False,
                                   "text": "Fixed. The callback was redirecting to a route that did not exist."}),
    ])
    # Left out: Armillary reads Claude Code and Factory Droid from their own files.
    add_thread(conn, 2, "Refactor the API layer", "claudeAgent", "claudeAgent", "claude-sonnet-4-5",
               [(0, *user("msg-4", "Refactor the API layer to use the new router."))])
    add_thread(conn, 3, "Update the changelog", "acpRegistry", "acpRegistry_factory_droid", "default",
               [(0, *user("msg-5", "Write the changelog for the next version."))])
    # Left out: deleted.
    add_thread(conn, 4, "Deleted thread", "acpRegistry", "acpRegistry_devin", "devin-2.0",
               [(0, *user("msg-6", "This thread was deleted."))], deleted_at="2026-10-14T12:00:00.000Z")
    conn.commit()
    conn.close()
    print(f"Wrote {USERDATA}")


if __name__ == "__main__":
    main()
