//! OpenAPI 3.1.0 specification served at `/api/v1/openapi.json`.
//!
//! Mirrors `rebuild/rslaser/api/openapi.py`.

use serde_json::{Value, json};

pub const OPENAPI_VERSION: &str = "1.0.0";

fn resp(desc: &str, schema: Option<Value>) -> Value {
    match schema {
        Some(s) => json!({
            "description": desc,
            "content": { "application/json": { "schema": s } }
        }),
        None => json!({ "description": desc }),
    }
}

/// Build the OpenAPI 3.1 description; `queue_intake == false` documents `403 queue_intake_off`.
pub fn openapi(queue_intake: bool) -> Value {
    let error_schema = json!({
        "type": "object",
        "required": ["error"],
        "properties": {
            "error": {
                "type": "object",
                "required": ["code", "message"],
                "properties": {
                    "code": { "type": "string" },
                    "message": { "type": "string" }
                }
            }
        }
    });
    let event_schema = json!({
        "type": "object",
        "required": ["seq", "t", "type"],
        "properties": {
            "seq": { "type": "integer", "description": "increasing per server run" },
            "t": { "type": "number", "description": "Unix time" },
            "type": {
                "type": "string",
                "enum": [
                    "job_started", "job_finished", "alarm", "alarm_cleared", "state", "armed",
                    "disarmed", "breakpoint", "queue_changed", "sheet_done", "queue_waiting",
                    "intake_submitted", "intake_approved", "intake_rejected", "remnant_saved"
                ]
            },
            "source": {
                "type": "string",
                "enum": ["real", "simulator", "dry_run", "practice"],
                "description": "job events: where the job ran"
            }
        },
        "additionalProperties": true
    });
    let pending_schema = json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "name": { "type": "string" },
            "file": { "type": "string" },
            "quantity": { "type": "integer" },
            "material": { "type": "string" },
            "thickness_mm": { "type": "number" },
            "sheet": { "type": "string" },
            "note": { "type": "string" },
            "reference": { "type": "string" },
            "source": { "type": "string" },
            "client": { "type": "string" },
            "submitted": { "type": "number" },
            "status": { "type": "string", "const": "pending_approval" }
        }
    });
    let submit_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "path": { "type": "string", "description": "a .chf / .dxf / .svg file inside one of the API's job folders" },
            "filename": { "type": "string", "description": "with content_base64: the uploaded drawing's name (.chf/.dxf/.svg)" },
            "content_base64": { "type": "string", "contentEncoding": "base64" },
            "name": { "type": "string", "maxLength": 120 },
            "quantity": { "type": "integer", "minimum": 1, "maximum": 9999 },
            "material": { "type": "string", "maxLength": 80 },
            "thickness_mm": { "type": "number", "minimum": 0, "maximum": 200 },
            "sheet": { "type": "string", "maxLength": 80 },
            "note": { "type": "string", "maxLength": 500 },
            "reference": { "type": "string", "maxLength": 120 }
        }
    });

    let post_desc = if queue_intake {
        "Never starts anything. The operator approves it on the Run screen \
(Queue > Approve); even then it runs only after 'Sheet loaded: start'. \
A submission carries no cutting parameters."
    } else {
        "Never starts anything. The operator approves it on the Run screen \
(Queue > Approve); even then it runs only after 'Sheet loaded: start'. \
A submission carries no cutting parameters. Queue intake is switched off on this machine: \
403 queue_intake_off."
    };

    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "rslaser automation API",
            "version": OPENAPI_VERSION,
            "license": { "name": "MIT" },
            "description": "Read-only status and events of one rslaser machine PC, plus queue intake that needs the operator's approval. There is no remote start, stop, hold, arm, move or approval; see docs/dev/API.md."
        },
        "servers": [{ "url": "/api/v1" }],
        "components": {
            "securitySchemes": { "bearer": { "type": "http", "scheme": "bearer" } },
            "schemas": {
                "Error": error_schema,
                "Event": event_schema,
                "PendingJob": pending_schema,
                "Submission": submit_schema
            }
        },
        "security": [{ "bearer": [] }],
        "paths": {
            "/health": {
                "get": {
                    "summary": "Reachability (no token, no data)",
                    "security": [],
                    "responses": { "200": resp("up", Some(json!({"type": "object"}))) }
                }
            },
            "/openapi.json": {
                "get": {
                    "summary": "This description",
                    "security": [],
                    "responses": { "200": resp("OpenAPI 3.1", Some(json!({"type": "object"}))) }
                }
            },
            "/status": {
                "get": {
                    "summary": "Machine, job and queue status (read-only)",
                    "description": "What the program published last (about once a second). `remote_control` is always false.",
                    "responses": {
                        "200": resp("status", Some(json!({"type": "object"}))),
                        "401": resp("missing or wrong token", Some(error_schema.clone())),
                        "403": resp("refused (see the code)", Some(error_schema.clone())),
                        "429": resp("rate limit", None)
                    }
                }
            },
            "/queue": {
                "get": {
                    "summary": "Queue entries and jobs waiting for approval",
                    "responses": {
                        "200": resp("queue", Some(json!({
                            "type": "object",
                            "properties": {
                                "entries": { "type": "array", "items": { "type": "object" } },
                                "pending_approval": { "type": "array", "items": pending_schema },
                                "queue_intake": { "type": "boolean" }
                            }
                        }))),
                        "401": resp("missing or wrong token", Some(error_schema.clone())),
                        "403": resp("refused (see the code)", Some(error_schema.clone())),
                        "429": resp("rate limit", None)
                    }
                },
                "post": {
                    "summary": "Submit a job; it waits for the operator's approval at the machine",
                    "description": post_desc,
                    "requestBody": {
                        "required": true,
                        "content": { "application/json": { "schema": submit_schema } }
                    },
                    "responses": {
                        "202": resp("pending approval", Some(pending_schema)),
                        "400": resp("invalid submission", Some(error_schema.clone())),
                        "401": resp("missing or wrong token", Some(error_schema.clone())),
                        "403": resp("refused (see the code)", Some(error_schema.clone())),
                        "404": resp("file not found", Some(error_schema.clone())),
                        "411": resp("Content-Length required", Some(error_schema.clone())),
                        "413": resp("too large", Some(error_schema.clone())),
                        "415": resp("not JSON", Some(error_schema.clone())),
                        "429": resp("rate limit", None)
                    }
                }
            },
            "/events": {
                "get": {
                    "summary": "Events after a sequence number (long poll)",
                    "parameters": [
                        { "name": "after", "in": "query", "schema": { "type": "integer", "default": 0 } },
                        { "name": "limit", "in": "query", "schema": { "type": "integer", "default": 100, "maximum": 500 } },
                        { "name": "wait", "in": "query", "schema": { "type": "number", "default": 0, "maximum": 20 } }
                    ],
                    "responses": {
                        "200": resp("events", Some(json!({
                            "type": "object",
                            "properties": {
                                "events": { "type": "array", "items": event_schema },
                                "next": { "type": "integer" },
                                "lost": { "type": "integer" }
                            }
                        }))),
                        "401": resp("missing or wrong token", Some(error_schema.clone())),
                        "403": resp("refused (see the code)", Some(error_schema.clone())),
                        "429": resp("rate limit", None)
                    }
                }
            },
            "/ws": {
                "get": {
                    "summary": "WebSocket event stream (read-only)",
                    "description": "Upgrade to a WebSocket (RFC 6455). Token: Authorization header or ?token=. At most 4 streams; closed after an hour (reconnect).",
                    "parameters": [
                        { "name": "token", "in": "query", "schema": { "type": "string" } }
                    ],
                    "responses": {
                        "101": resp("switching protocols", None),
                        "401": resp("missing or wrong token", Some(error_schema.clone())),
                        "403": resp("refused (see the code)", Some(error_schema.clone())),
                        "426": resp("not a WebSocket", Some(error_schema)),
                        "429": resp("rate limit", None),
                        "503": resp("too many streams", None)
                    }
                }
            }
        }
    })
}
