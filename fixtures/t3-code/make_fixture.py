#!/usr/bin/env python3
"""Regenerate the synthetic T3 Code fixture database at fixtures/t3-code/userdata/statev2.sqlite.

All names, paths, titles and message texts are invented. The schema follows
apps/server/src/persistence/Migrations/055_OrchestrationV2.ts and
OrchestrationV2/Foundation.ts from https://github.com/pingdotgg/t3code (MIT).

Usage: python3 fixtures/t3-code/make_fixture.py
"""
import json
import os
import sqlite3
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
DB_PATH = os.path.join(HERE, "userdata", "statev2.sqlite")

SCHEMA = """
CREATE TABLE projection_projects (
    project_id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    workspace_root TEXT NOT NULL,
    default_model TEXT,
    scripts_json TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    deleted_at TEXT
);

CREATE TABLE orchestration_v2_projection_threads (
    thread_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    title TEXT NOT NULL,
    default_provider TEXT NOT NULL,
    runtime_mode TEXT NOT NULL,
    interaction_mode TEXT NOT NULL,
    active_provider_thread_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    archived_at TEXT,
    deleted_at TEXT,
    payload_json TEXT NOT NULL,
    provider_instance_id TEXT
);

CREATE TABLE orchestration_v2_projection_provider_threads (
    provider_thread_id TEXT PRIMARY KEY,
    thread_id TEXT,
    owner_node_id TEXT,
    provider TEXT NOT NULL,
    provider_session_id TEXT,
    status TEXT NOT NULL,
    first_run_ordinal INTEGER,
    last_run_ordinal INTEGER,
    updated_at TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    driver TEXT,
    provider_instance_id TEXT
);

CREATE TABLE orchestration_v2_projection_runs (
    run_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    provider TEXT NOT NULL,
    provider_thread_id TEXT,
    status TEXT NOT NULL,
    requested_at TEXT NOT NULL,
    completed_at TEXT,
    payload_json TEXT NOT NULL,
    provider_instance_id TEXT
);

CREATE TABLE orchestration_v2_projection_turn_items (
    turn_item_id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    run_id TEXT,
    node_id TEXT,
    provider_thread_id TEXT,
    provider_turn_id TEXT,
    parent_item_id TEXT,
    ordinal INTEGER NOT NULL,
    type TEXT NOT NULL,
    status TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    payload_json TEXT NOT NULL
);
"""


def thread_payload(provider_instance_id, model):
    return json.dumps({
        "id": "thread-1",
        "projectId": "proj-1",
        "title": "Fix the login redirect",
        "providerInstanceId": provider_instance_id,
        "modelSelection": model,
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "createdAt": "2026-10-12T09:00:00Z",
        "updatedAt": "2026-10-12T10:30:00Z",
        "deletedAt": None,
    })


def provider_thread_payload(driver, provider_instance_id, native_id):
    return json.dumps({
        "id": "pt-1",
        "driver": driver,
        "providerInstanceId": provider_instance_id,
        "providerSessionId": None,
        "appThreadId": "thread-1",
        "ownerNodeId": None,
        "nativeThreadRef": {
            "driver": driver,
            "nativeId": native_id,
            "strength": "strong",
        },
        "nativeConversationHeadRef": None,
        "status": "idle",
        "firstRunOrdinal": 1,
        "lastRunOrdinal": 1,
        "handoffIds": [],
        "forkedFrom": None,
        "createdAt": "2026-10-12T09:00:00Z",
        "updatedAt": "2026-10-12T10:30:00Z",
    })


def run_payload(model):
    return json.dumps({
        "id": "run-1",
        "threadId": "thread-1",
        "ordinal": 1,
        "providerInstanceId": "devin",
        "modelSelection": model,
        "providerThreadId": "pt-1",
        "userMessageId": "msg-1",
        "rootNodeId": "node-1",
        "activeAttemptId": None,
        "status": "completed",
        "requestedAt": "2026-10-12T09:00:00Z",
        "startedAt": "2026-10-12T09:00:05Z",
        "completedAt": "2026-10-12T10:30:00Z",
        "checkpointId": None,
        "contextHandoffId": None,
    })


def main():
    os.makedirs(os.path.dirname(DB_PATH), exist_ok=True)
    if os.path.exists(DB_PATH):
        os.remove(DB_PATH)
    conn = sqlite3.connect(DB_PATH)
    conn.executescript(SCHEMA)

    # Project
    conn.execute(
        "INSERT INTO projection_projects VALUES (?,?,?,?,?,?,?,?)",
        (
            "proj-1",
            "web-app",
            "/Users/developer/code/web-app",
            None,
            "[]",
            "2026-10-01T00:00:00Z",
            "2026-10-12T10:30:00Z",
            None,
        ),
    )

    # Thread 1: Devin (acpRegistry) -- IMPORTED (Armillary has no Devin history importer)
    conn.execute(
        "INSERT INTO orchestration_v2_projection_threads VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
        (
            "thread-1",
            "proj-1",
            "Fix the login redirect",
            "acpRegistry",
            "full-access",
            "default",
            "pt-1",
            "2026-10-12T09:00:00Z",
            "2026-10-12T10:30:00Z",
            None,
            None,
            thread_payload("devin", "devin-2.0"),
            "devin",
        ),
    )
    conn.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
        (
            "pt-1",
            "thread-1",
            None,
            "acpRegistry",
            None,
            "idle",
            1,
            1,
            "2026-10-12T10:30:00Z",
            provider_thread_payload("acpRegistry", "devin", "devin-session-abc123"),
            "acpRegistry",
            "devin",
        ),
    )
    conn.execute(
        "INSERT INTO orchestration_v2_projection_runs VALUES (?,?,?,?,?,?,?,?,?,?)",
        (
            "run-1",
            "thread-1",
            1,
            "acpRegistry",
            "pt-1",
            "completed",
            "2026-10-12T09:00:00Z",
            "2026-10-12T10:30:00Z",
            run_payload("devin-2.0"),
            "devin",
        ),
    )

    # Turn items for thread-1: a user message, an assistant message with a tool call,
    # and a reasoning item that must NOT be imported.
    items = [
        (
            "item-1",
            "thread-1",
            "run-1",
            "node-1",
            "pt-1",
            None,
            None,
            1,
            "user_message",
            "completed",
            "2026-10-12T09:00:00Z",
            json.dumps({
                "id": "item-1",
                "threadId": "thread-1",
                "runId": "run-1",
                "nodeId": "node-1",
                "ordinal": 1,
                "status": "completed",
                "type": "user_message",
                "messageId": "msg-1",
                "text": "The login page redirects to a 404 after sign-in. Fix it.",
                "inputIntent": "turn_start",
                "attachments": [],
            }),
        ),
        (
            "item-2",
            "thread-1",
            "run-1",
            "node-2",
            "pt-1",
            None,
            "item-1",
            2,
            "assistant_message",
            "completed",
            "2026-10-12T09:05:00Z",
            json.dumps({
                "id": "item-2",
                "threadId": "thread-1",
                "runId": "run-1",
                "nodeId": "node-2",
                "ordinal": 2,
                "status": "completed",
                "type": "assistant_message",
                "messageId": "msg-2",
                "text": "I will check the auth callback route.",
                "streaming": False,
            }),
        ),
        (
            "item-3",
            "thread-1",
            "run-1",
            "node-3",
            "pt-1",
            None,
            "item-2",
            3,
            "reasoning",
            "completed",
            "2026-10-12T09:06:00Z",
            json.dumps({
                "id": "item-3",
                "threadId": "thread-1",
                "runId": "run-1",
                "nodeId": "node-3",
                "ordinal": 3,
                "status": "completed",
                "type": "reasoning",
                "text": "The callback URL might be misconfigured in the OAuth provider settings.",
                "streaming": False,
            }),
        ),
        (
            "item-4",
            "thread-1",
            "run-1",
            "node-4",
            "pt-1",
            None,
            "item-2",
            4,
            "command_execution",
            "completed",
            "2026-10-12T09:10:00Z",
            json.dumps({
                "id": "item-4",
                "threadId": "thread-1",
                "runId": "run-1",
                "nodeId": "node-4",
                "ordinal": 4,
                "status": "completed",
                "type": "command_execution",
                "input": "cat src/auth/callback.ts",
                "description": "Read the auth callback route",
                "output": "export function callback() { return redirect('/dashboard'); }",
                "exitCode": 0,
            }),
        ),
        (
            "item-5",
            "thread-1",
            "run-1",
            "node-5",
            "pt-1",
            None,
            "item-2",
            5,
            "file_change",
            "completed",
            "2026-10-12T09:30:00Z",
            json.dumps({
                "id": "item-5",
                "threadId": "thread-1",
                "runId": "run-1",
                "nodeId": "node-5",
                "ordinal": 5,
                "status": "completed",
                "type": "file_change",
                "fileName": "src/auth/callback.ts",
                "operation": "edit",
                "additions": 3,
                "deletions": 1,
            }),
        ),
        (
            "item-6",
            "thread-1",
            "run-1",
            "node-6",
            "pt-1",
            None,
            "item-2",
            6,
            "assistant_message",
            "completed",
            "2026-10-12T10:30:00Z",
            json.dumps({
                "id": "item-6",
                "threadId": "thread-1",
                "runId": "run-1",
                "nodeId": "node-6",
                "ordinal": 6,
                "status": "completed",
                "type": "assistant_message",
                "messageId": "msg-3",
                "text": "Fixed. The callback was redirecting to a route that did not exist.",
                "streaming": False,
            }),
        ),
    ]
    for item in items:
        conn.execute(
            "INSERT INTO orchestration_v2_projection_turn_items VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
            item,
        )

    # Thread 2: Claude Code (claudeAgent) -- SKIPPED (Armillary imports claude-code itself)
    conn.execute(
        "INSERT INTO orchestration_v2_projection_threads VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
        (
            "thread-2",
            "proj-1",
            "Refactor the API layer",
            "claudeAgent",
            "full-access",
            "default",
            "pt-2",
            "2026-10-11T14:00:00Z",
            "2026-10-11T16:00:00Z",
            None,
            None,
            json.dumps({
                "id": "thread-2",
                "projectId": "proj-1",
                "title": "Refactor the API layer",
                "providerInstanceId": "claudeAgent",
                "modelSelection": "claude-sonnet-4-5",
                "runtimeMode": "full-access",
                "interactionMode": "default",
                "createdAt": "2026-10-11T14:00:00Z",
                "updatedAt": "2026-10-11T16:00:00Z",
                "deletedAt": None,
            }),
            "claudeAgent",
        ),
    )
    conn.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
        (
            "pt-2",
            "thread-2",
            None,
            "claudeAgent",
            None,
            "idle",
            1,
            1,
            "2026-10-11T16:00:00Z",
            provider_thread_payload("claudeAgent", "claudeAgent", "claude-session-xyz"),
            "claudeAgent",
            "claudeAgent",
        ),
    )
    conn.execute(
        "INSERT INTO orchestration_v2_projection_turn_items VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
        (
            "item-7",
            "thread-2",
            "run-2",
            "node-7",
            "pt-2",
            None,
            None,
            1,
            "user_message",
            "completed",
            "2026-10-11T14:00:00Z",
            json.dumps({
                "id": "item-7",
                "threadId": "thread-2",
                "runId": "run-2",
                "nodeId": "node-7",
                "ordinal": 1,
                "status": "completed",
                "type": "user_message",
                "messageId": "msg-4",
                "text": "Refactor the API layer to use the new router.",
                "inputIntent": "turn_start",
                "attachments": [],
            }),
        ),
    )

    # Thread 3: deleted thread -- SKIPPED (deleted_at is set)
    conn.execute(
        "INSERT INTO orchestration_v2_projection_threads VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
        (
            "thread-3",
            "proj-1",
            "Deleted thread",
            "acpRegistry",
            "full-access",
            "default",
            None,
            "2026-10-10T10:00:00Z",
            "2026-10-10T11:00:00Z",
            None,
            "2026-10-10T12:00:00Z",
            json.dumps({
                "id": "thread-3",
                "projectId": "proj-1",
                "title": "Deleted thread",
                "providerInstanceId": "devin",
                "modelSelection": "devin-2.0",
                "runtimeMode": "full-access",
                "interactionMode": "default",
                "createdAt": "2026-10-10T10:00:00Z",
                "updatedAt": "2026-10-10T11:00:00Z",
                "deletedAt": "2026-10-10T12:00:00Z",
            }),
            "devin",
        ),
    )

    conn.commit()
    conn.close()
    print(f"Wrote {DB_PATH}")


if __name__ == "__main__":
    main()
