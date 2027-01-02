// crates/locaility-server/src/admin/openapi_paths_core.rs
// SPDX-License-Identifier: AGPL-3.0-or-later
//! OpenAPI 3.1.0 reusable `X-LOCAILITY-*` header parameters and core non-admin
//! endpoints (`/health`, `/openapi.json`, `/v1/*`, and `/events*`).

use serde_json::{json, Map, Value};

pub(super) fn common_header_parameters() -> Value {
    json!({
        "XLocailitySlot": {
            "name": "X-LOCAILITY-Slot",
            "in": "header",
            "required": false,
            "description": "Target slot name (e.g. `local-gpu`, `worker-gpu`) or slot UUID (full 36-char UUID or unambiguous 8+ hex prefix).",
            "schema": { "type": "string" }
        },
        "XLocailityNode": {
            "name": "X-LOCAILITY-Node",
            "in": "header",
            "required": false,
            "description": "Target node name (`local` or worker name) or worker UUID (full 36-char UUID or unambiguous 8+ hex prefix).",
            "schema": { "type": "string" }
        },
        "XLocailityPinMode": {
            "name": "X-LOCAILITY-Pin-Mode",
            "in": "header",
            "required": false,
            "description": "Target pin enforcement: `preferred` (default, fails over when unavailable) or `strict` (returns 503 if unavailable).",
            "schema": { "type": "string", "enum": ["preferred", "strict"] }
        },
        "XLocailityTask": {
            "name": "X-LOCAILITY-Task",
            "in": "header",
            "required": false,
            "description": "Logical task ID used to claim and reuse a persistent slot hold across multi-round agent turns.",
            "schema": { "type": "string" }
        },
        "XLocailityAgent": {
            "name": "X-LOCAILITY-Agent",
            "in": "header",
            "required": false,
            "description": "Calling agent identifier recorded in usage telemetry and live stream views.",
            "schema": { "type": "string" }
        },
        "XLocailitySession": {
            "name": "X-LOCAILITY-Session",
            "in": "header",
            "required": false,
            "description": "Optional session key for soft KV-cache prefix stickiness across replicas.",
            "schema": { "type": "string" }
        },
        "XLocailityUrgency": {
            "name": "X-LOCAILITY-Urgency",
            "in": "header",
            "required": false,
            "description": "Latency SLA hint for bandit model selection (`interactive`, `normal`, or `background`).",
            "schema": { "type": "string", "enum": ["interactive", "normal", "background"] }
        },
        "XLocailityPromptId": {
            "name": "X-LOCAILITY-Prompt-Id",
            "in": "header",
            "required": false,
            "description": "Zero-token prompt identity UUID (or idempotency token) used to deduplicate crash-recovered prompt retries in place without consuming LLM tokens.",
            "schema": { "type": "string" }
        },
        "XLocailityApiVersion": {
            "name": "X-LOCAILITY-API-Version",
            "in": "header",
            "required": false,
            "description": "Negotiated Admin API major version (currently `1`).",
            "schema": { "type": "string", "default": "1" }
        }
    })
}

fn routing_header_refs() -> Value {
    json!([
        { "$ref": "#/components/parameters/XLocailitySlot" },
        { "$ref": "#/components/parameters/XLocailityNode" },
        { "$ref": "#/components/parameters/XLocailityPinMode" },
        { "$ref": "#/components/parameters/XLocailityTask" },
        { "$ref": "#/components/parameters/XLocailityAgent" },
        { "$ref": "#/components/parameters/XLocailitySession" },
        { "$ref": "#/components/parameters/XLocailityUrgency" },
        { "$ref": "#/components/parameters/XLocailityPromptId" }
    ])
}

fn inference_responses(desc_200: &str) -> Value {
    json!({
        "200": {
            "description": desc_200,
            "headers": {
                "X-LOCAILITY-Model": { "schema": { "type": "string" }, "description": "Resolved model alias served." },
                "X-LOCAILITY-Slot": { "schema": { "type": "string" }, "description": "Slot name that executed the request." },
                "X-LOCAILITY-Slot-UUID": { "schema": { "type": "string" }, "description": "Stable RFC 4122 UUID of the serving slot." },
                "X-LOCAILITY-Node": { "schema": { "type": "string" }, "description": "Node name (`local` or worker) that executed the request." },
                "X-LOCAILITY-Node-UUID": { "schema": { "type": "string" }, "description": "Stable RFC 4122 UUID of the serving node." },
                "X-LOCAILITY-Prompt-Id": { "schema": { "type": "string" }, "description": "Resolved RFC 4122 UUID tracking this logical prompt in QueueStore." },
                "X-LOCAILITY-Queue-Ms": { "schema": { "type": "integer" }, "description": "Milliseconds spent waiting in queue/placement before dispatch." }
            }
        },
        "404": { "description": "Unknown model.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/GatewayError" } } } },
        "413": { "description": "Model exceeds slot hardware capacity.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/GatewayError" } } } },
        "429": { "description": "Model FIFO queue is full.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/GatewayError" } } } },
        "503": { "description": "Queue timeout or target node/slot unavailable.", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/GatewayError" } } } }
    })
}

pub(super) fn insert_core_paths(paths: &mut Map<String, Value>) {
    paths.insert(
        "/health".into(),
        json!({
            "get": {
                "tags": ["Health & Event Bus"],
                "summary": "Gateway liveness and queue/slot summary",
                "description": "Unauthenticated liveness probe returning active gateway version, Admin API contract version, configured slot and node counts, and atomic queued/running request totals.",
                "responses": {
                    "200": { "description": "Gateway is healthy (`status: ok`)." }
                }
            }
        }),
    );

    paths.insert(
        "/openapi.json".into(),
        json!({
            "get": {
                "tags": ["Health & Event Bus"],
                "summary": "OpenAPI 3.1.0 specification",
                "description": "Machine-readable OpenAPI 3.1.0 specification for all inference, event bus, and admin endpoints on this gateway.",
                "responses": {
                    "200": { "description": "OpenAPI 3.1.0 JSON document." }
                }
            }
        }),
    );

    paths.insert(
        "/llms.txt".into(),
        json!({
            "get": {
                "tags": ["Health & Event Bus"],
                "summary": "Unified single-file LLM Markdown API reference",
                "description": "Returns the complete Gateway HTTP API specification (base URL, auth, slot/worker UUID targeting, X-LOCAILITY-* headers, quick-start cURL snippets, and all inference, event bus, and admin endpoints) as a single Markdown document. Also served at `/LLM.txt`, `/llm.txt`, and `/llms-full.txt`.",
                "responses": {
                    "200": {
                        "description": "Unified Markdown API specification (`text/plain; charset=utf-8`).",
                        "content": {
                            "text/plain": {
                                "schema": { "type": "string" }
                            }
                        }
                    }
                }
            }
        }),
    );

    paths.insert(
        "/v1/models".into(),
        json!({
            "get": {
                "tags": ["Inference & Protocols"],
                "summary": "List configured models and virtual pools",
                "description": "OpenAI-compatible model listing enriched with `loaded` state and current `slot` location.",
                "responses": {
                    "200": { "description": "OpenAI model list object (`object: list`)." }
                }
            }
        }),
    );

    paths.insert(
        "/v1/chat/completions".into(),
        json!({
            "post": {
                "tags": ["Inference & Protocols"],
                "summary": "Create OpenAI chat completion (JSON or SSE stream)",
                "description": "Dispatches an OpenAI Chat Completions request (`model` may be an alias, `auto`, `auto:<task>`, or `pool:<id>`), automatically loading or routing across local and worker slots with optional parameter profile posture injection and secret redaction.",
                "parameters": routing_header_refs(),
                "requestBody": {
                    "required": true,
                    "content": {
                        "application/json": {
                            "schema": {
                                "type": "object",
                                "required": ["model", "messages"],
                                "properties": {
                                    "model": { "type": "string" },
                                    "messages": { "type": "array", "items": { "type": "object" } },
                                    "stream": { "type": "boolean" },
                                    "max_tokens": { "type": "integer" },
                                    "temperature": { "type": "number" }
                                }
                            }
                        }
                    }
                },
                "responses": inference_responses("Chat completion JSON payload or `text/event-stream` SSE chunks.")
            }
        }),
    );

    paths.insert(
        "/v1/completions".into(),
        json!({
            "post": {
                "tags": ["Inference & Protocols"],
                "summary": "Create legacy text completion",
                "description": "OpenAI-compatible `/v1/completions` prompt completion endpoint with slot scheduling and usage tracking.",
                "parameters": routing_header_refs(),
                "requestBody": {
                    "required": true,
                    "content": { "application/json": { "schema": { "type": "object", "required": ["model", "prompt"] } } }
                },
                "responses": inference_responses("Completion JSON payload or SSE stream.")
            }
        }),
    );

    paths.insert(
        "/v1/embeddings".into(),
        json!({
            "post": {
                "tags": ["Inference & Protocols"],
                "summary": "Create vector embeddings",
                "description": "OpenAI-compatible `/v1/embeddings` vector generation endpoint.",
                "parameters": routing_header_refs(),
                "requestBody": {
                    "required": true,
                    "content": { "application/json": { "schema": { "type": "object", "required": ["model", "input"] } } }
                },
                "responses": inference_responses("Embedding list JSON payload.")
            }
        }),
    );

    paths.insert(
        "/v1/images/generations".into(),
        json!({
            "post": {
                "tags": ["Inference & Protocols"],
                "summary": "Generate 2D images (`Modality::ImageOut`)",
                "description": "OpenAI-compatible `/v1/images/generations` endpoint enforcing a strict Tier-1 `image_out` modality gate across managed `sdcpp` (`stable-diffusion.cpp`) slots and external image backends.",
                "parameters": routing_header_refs(),
                "requestBody": {
                    "required": true,
                    "content": { "application/json": { "schema": { "type": "object", "required": ["prompt"] } } }
                },
                "responses": inference_responses("OpenAI image generation JSON response.")
            }
        }),
    );

    paths.insert(
        "/v1/3d/generations".into(),
        json!({
            "post": {
                "tags": ["Inference & Protocols"],
                "summary": "Generate 3D meshes from text or reference image (`Modality::Mesh3dOut`)",
                "description": "Additive 3D asset generation endpoint enforcing a strict Tier-1 `mesh_3d_out` modality gate. Accepts `application/json` text-to-3D prompts or `multipart/form-data` image-to-3D uploads and streams binary `model/gltf-binary` (`.glb`), `.obj`, `.ply`, or JSON `b64_json` payloads.",
                "parameters": routing_header_refs(),
                "requestBody": {
                    "required": true,
                    "content": {
                        "application/json": { "schema": { "type": "object", "properties": { "model": { "type": "string" }, "prompt": { "type": "string" }, "format": { "type": "string", "enum": ["glb", "obj", "ply"] } } } },
                        "multipart/form-data": { "schema": { "type": "object", "required": ["image"] } }
                    }
                },
                "responses": inference_responses("Binary 3D mesh (`model/gltf-binary`) or JSON `b64_json` response.")
            }
        }),
    );

    paths.insert(
        "/v1/videos/generations".into(),
        json!({
            "post": {
                "tags": ["Inference & Protocols"],
                "summary": "Generate video clips from text or reference image (`Modality::VideoOut`)",
                "description": "Additive video generation endpoint enforcing a strict Tier-1 `video_out` modality gate across configured text-to-video and image-to-video runtimes.",
                "parameters": routing_header_refs(),
                "requestBody": {
                    "required": true,
                    "content": {
                        "application/json": { "schema": { "type": "object", "required": ["prompt"] } },
                        "multipart/form-data": { "schema": { "type": "object", "required": ["image"] } }
                    }
                },
                "responses": inference_responses("Binary video stream (`video/mp4`) or JSON `b64_json` response.")
            }
        }),
    );

    paths.insert(
        "/v1/audio/transcriptions".into(),
        json!({
            "post": {
                "tags": ["Inference & Protocols"],
                "summary": "Transcribe speech audio (`Modality::AudioIn`)",
                "description": "OpenAI-compatible `/v1/audio/transcriptions` speech-to-text endpoint accepting `multipart/form-data` binary audio uploads and JSON bodies under a strict Tier-1 `audio_in` modality gate.",
                "parameters": routing_header_refs(),
                "requestBody": {
                    "required": true,
                    "content": {
                        "multipart/form-data": { "schema": { "type": "object", "required": ["file"] } },
                        "application/json": { "schema": { "type": "object" } }
                    }
                },
                "responses": inference_responses("Transcription JSON or text payload.")
            }
        }),
    );

    paths.insert(
        "/v1/audio/translations".into(),
        json!({
            "post": {
                "tags": ["Inference & Protocols"],
                "summary": "Translate speech audio to English (`Modality::AudioIn`)",
                "description": "OpenAI-compatible `/v1/audio/translations` endpoint accepting `multipart/form-data` audio uploads under a strict Tier-1 `audio_in` modality gate.",
                "parameters": routing_header_refs(),
                "requestBody": {
                    "required": true,
                    "content": {
                        "multipart/form-data": { "schema": { "type": "object", "required": ["file"] } },
                        "application/json": { "schema": { "type": "object" } }
                    }
                },
                "responses": inference_responses("Translated transcription payload.")
            }
        }),
    );

    paths.insert(
        "/v1/audio/speech".into(),
        json!({
            "post": {
                "tags": ["Inference & Protocols"],
                "summary": "Synthesize speech or audio (`Modality::AudioOut`)",
                "description": "OpenAI-compatible `/v1/audio/speech` text-to-speech endpoint enforcing a strict Tier-1 `audio_out` modality gate and returning raw binary audio (`audio/mpeg`, `audio/wav`, etc.).",
                "parameters": routing_header_refs(),
                "requestBody": {
                    "required": true,
                    "content": { "application/json": { "schema": { "type": "object", "required": ["input"] } } }
                },
                "responses": inference_responses("Binary synthesized audio payload.")
            }
        }),
    );

    paths.insert(
        "/v1/messages".into(),
        json!({
            "post": {
                "tags": ["Inference & Protocols"],
                "summary": "Create Anthropic Messages API response",
                "description": "Native Anthropic `/v1/messages` protocol adapter (including tool calls, thinking blocks, and Anthropic SSE event framing) backed by local and worker slots.",
                "parameters": routing_header_refs(),
                "requestBody": {
                    "required": true,
                    "content": { "application/json": { "schema": { "type": "object", "required": ["model", "messages"] } } }
                },
                "responses": inference_responses("Anthropic Message object or SSE event stream.")
            }
        }),
    );

    paths.insert(
        "/v1/responses".into(),
        json!({
            "post": {
                "tags": ["Inference & Protocols"],
                "summary": "Create OpenAI Responses API output",
                "description": "Native OpenAI `/v1/responses` protocol adapter (structured `input`, tool use, reasoning items, and Responses SSE streaming).",
                "parameters": routing_header_refs(),
                "requestBody": {
                    "required": true,
                    "content": { "application/json": { "schema": { "type": "object", "required": ["model", "input"] } } }
                },
                "responses": inference_responses("Responses API JSON object or SSE stream.")
            }
        }),
    );

    paths.insert(
        "/events".into(),
        json!({
            "get": {
                "tags": ["Health & Event Bus"],
                "summary": "Stream gateway lifecycle events over SSE",
                "description": "Server-Sent Events (`text/event-stream`) feed of slot, queue, task, and node lifecycle transitions. Supports `types`, `model`, `node`, `task`, and `since` query filters.",
                "security": [{ "AdminBearerAuth": [] }],
                "responses": { "200": { "description": "Continuous SSE event stream." } }
            }
        }),
    );

    paths.insert(
        "/events/ws".into(),
        json!({
            "get": {
                "tags": ["Health & Event Bus"],
                "summary": "Stream gateway lifecycle events over WebSocket",
                "description": "WebSocket upgrade streaming NDJSON/JSON gateway lifecycle events with replay from `since` sequence ID.",
                "security": [{ "AdminBearerAuth": [] }],
                "responses": { "101": { "description": "Switching Protocols (WebSocket event stream)." } }
            }
        }),
    );

    paths.insert(
        "/events/wait".into(),
        json!({
            "get": {
                "tags": ["Health & Event Bus"],
                "summary": "Long-poll until a matching event condition fires",
                "description": "Zero-polling wait endpoint backing `llm-use wait` and `locaility_wait`. Blocks up to `timeout` seconds until `for` (`open`, `idle`, `ready`, `drained`, `done`, or event globs) is satisfied.",
                "security": [{ "AdminBearerAuth": [] }],
                "responses": {
                    "200": { "description": "Matching event or immediate state satisfaction JSON." },
                    "408": { "description": "Wait timeout expired before a matching event arrived." }
                }
            }
        }),
    );
}
