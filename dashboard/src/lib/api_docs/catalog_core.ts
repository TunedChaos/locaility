// dashboard/src/lib/api_docs/catalog_core.ts
// Core Inference (/v1/*) and Health / Event Bus (/health, /openapi.json, /events*) endpoints.

import type { ApiEndpointDef, ApiParamDef } from './types.ts';

const ROUTING_HEADERS: readonly ApiParamDef[] = [
	{
		name: 'X-LOCAILITY-Slot',
		in: 'header',
		type: 'string',
		description: 'Optional target slot name (e.g. local-gpu, worker-gpu) or slot UUID / 8+ hex prefix.'
	},
	{
		name: 'X-LOCAILITY-Node',
		in: 'header',
		type: 'string',
		description: 'Optional target node name (local or worker name) or worker UUID / 8+ hex prefix.'
	},
	{
		name: 'X-LOCAILITY-Pin-Mode',
		in: 'header',
		type: '"preferred" | "strict"',
		defaultVal: 'preferred',
		description: 'Fail over when target is busy/down (preferred) or fail fast with HTTP 503 (strict).'
	},
	{
		name: 'X-LOCAILITY-Task',
		in: 'header',
		type: 'string',
		description: 'Logical task ID to claim and reuse a persistent slot hold across turns.'
	},
	{
		name: 'X-LOCAILITY-Agent',
		in: 'header',
		type: 'string',
		description: 'Calling agent identifier recorded in usage telemetry and live streams.'
	}
];

export const CORE_ENDPOINTS: readonly ApiEndpointDef[] = [
	{
		id: 'get-v1-models',
		group: 'inference',
		method: 'GET',
		path: '/v1/models',
		auth: 'public',
		summary: 'List configured models and virtual pools',
		description:
			'OpenAI-compatible model catalog returning every configured local model alias and advertised virtual pool, enriched with whether it is currently loaded and in which slot.',
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'OpenAI model list object.',
				example: {
					object: 'list',
					data: [
						{ id: 'qwen4', object: 'model', owned_by: 'local', loaded: true, slot: 'local-gpu' },
						{ id: 'qwen3-4b', object: 'model', owned_by: 'local', loaded: true, slot: 'worker-gpu' }
					]
				}
			}
		],
		keywords: ['models', 'openai', 'list', 'pools', 'loaded']
	},
	{
		id: 'post-v1-chat-completions',
		group: 'inference',
		method: 'POST',
		path: '/v1/chat/completions',
		auth: 'public',
		summary: 'Create OpenAI chat completion (JSON or SSE stream)',
		description:
			'Primary OpenAI Chat Completions endpoint. Pass an explicit model alias, "auto", "auto:<task>" (e.g. "auto:code"), or a virtual pool ID. Automatically schedules slot placement, applies resolved model profile defaults, sanitizes secrets when configured, and stamps X-LOCAILITY-* routing headers on the reply.',
		params: ROUTING_HEADERS,
		bodyFields: [
			{ name: 'model', type: 'string', required: true, description: 'Model alias, "auto", "auto:<task>", or pool ID.' },
			{ name: 'messages', type: 'Array<{role: string, content: string}>', required: true, description: 'Conversation message list.' },
			{ name: 'stream', type: 'boolean', description: 'Stream incremental delta chunks over Server-Sent Events.' },
			{ name: 'max_tokens', type: 'integer', description: 'Maximum completion tokens (defaults to active profile posture when omitted).' },
			{ name: 'temperature', type: 'number', description: 'Sampling temperature override.' }
		],
		sampleBody: {
			model: 'auto:code',
			messages: [{ role: 'user', content: 'Write a constant-time byte slice equality check in Rust.' }],
			stream: false
		},
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Chat completion object (or text/event-stream when stream=true).',
				example: {
					id: 'chatcmpl-locaility-01',
					object: 'chat.completion',
					model: 'qwen4',
					choices: [
						{
							index: 0,
							message: { role: 'assistant', content: 'pub fn ct_eq(a: &[u8], b: &[u8]) -> bool { ... }' },
							finish_reason: 'stop'
						}
					],
					usage: { prompt_tokens: 28, completion_tokens: 64, total_tokens: 92 }
				}
			},
			{ status: 413, label: 'Payload Too Large', description: 'Requested model exceeds all eligible slot memory budgets.' },
			{ status: 503, label: 'Service Unavailable', description: 'Queue timeout or strict-pinned target unavailable.' }
		],
		keywords: ['chat', 'completions', 'openai', 'inference', 'stream', 'auto']
	},
	{
		id: 'post-v1-completions',
		group: 'inference',
		method: 'POST',
		path: '/v1/completions',
		auth: 'public',
		summary: 'Create legacy prompt completion',
		description: 'OpenAI-compatible raw prompt completion endpoint scheduled through the same slot queue and load balancer.',
		params: ROUTING_HEADERS,
		bodyFields: [
			{ name: 'model', type: 'string', required: true, description: 'Configured model alias or auto selector.' },
			{ name: 'prompt', type: 'string', required: true, description: 'Prompt text to complete.' },
			{ name: 'max_tokens', type: 'integer', description: 'Maximum tokens to generate.' }
		],
		sampleBody: { model: 'auto:small', prompt: 'Summarize FIFO fairness in one sentence:', max_tokens: 64 },
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Legacy text completion response.',
				example: { id: 'cmpl-01', object: 'text_completion', choices: [{ index: 0, text: ' Older tickets place first.', finish_reason: 'stop' }] }
			}
		]
	},
	{
		id: 'post-v1-embeddings',
		group: 'inference',
		method: 'POST',
		path: '/v1/embeddings',
		auth: 'public',
		summary: 'Create vector embeddings',
		description: 'OpenAI-compatible embeddings endpoint for semantic indexing and retrieval.',
		params: ROUTING_HEADERS,
		bodyFields: [
			{ name: 'model', type: 'string', required: true, description: 'Configured embedding model alias.' },
			{ name: 'input', type: 'string | string[]', required: true, description: 'Input string or batch of strings to embed.' }
		],
		sampleBody: { model: 'embed', input: ['slot placement', 'bandit routing'] },
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Embedding vector list.',
				example: { object: 'list', data: [{ object: 'embedding', index: 0, embedding: [0.014, -0.032, 0.089] }] }
			}
		]
	},
	{
		id: 'post-v1-messages',
		group: 'inference',
		method: 'POST',
		path: '/v1/messages',
		auth: 'public',
		summary: 'Create Anthropic Messages API response',
		description:
			'Native Anthropic Messages v1 protocol adapter supporting system prompts, tool_use / tool_result blocks, thinking blocks, and Anthropic SSE events.',
		params: ROUTING_HEADERS,
		bodyFields: [
			{ name: 'model', type: 'string', required: true, description: 'Configured local model alias or auto selector.' },
			{ name: 'max_tokens', type: 'integer', required: true, description: 'Upper bound on generated output tokens.' },
			{ name: 'messages', type: 'Array<{role: string, content: unknown}>', required: true, description: 'Anthropic user/assistant turns.' },
			{ name: 'system', type: 'string', description: 'Optional top-level system instruction.' }
		],
		sampleBody: {
			model: 'auto:code',
			max_tokens: 1024,
			messages: [{ role: 'user', content: 'Explain RFC 4122 version 4 UUID bit masks.' }]
		},
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Anthropic Message response object.',
				example: {
					id: 'msg_01',
					type: 'message',
					role: 'assistant',
					model: 'qwen4',
					content: [{ type: 'text', text: 'Byte 6 carries 0x40 (version 4) and byte 8 carries 0x80 (RFC 4122 variant).' }],
					stop_reason: 'end_turn'
				}
			}
		],
		keywords: ['anthropic', 'claude', 'messages', 'protocol']
	},
	{
		id: 'post-v1-responses',
		group: 'inference',
		method: 'POST',
		path: '/v1/responses',
		auth: 'public',
		summary: 'Create OpenAI Responses API output',
		description: 'Native OpenAI Responses v1 protocol adapter translating structured input items, function calls, and reasoning items.',
		params: ROUTING_HEADERS,
		bodyFields: [
			{ name: 'model', type: 'string', required: true, description: 'Configured local model alias or auto selector.' },
			{ name: 'input', type: 'string | Array<object>', required: true, description: 'Text string or structured input items.' },
			{ name: 'instructions', type: 'string', description: 'Optional system/developer instructions.' }
		],
		sampleBody: { model: 'auto', input: 'List three benefits of local-first inference.' },
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'OpenAI Responses object.',
				example: {
					id: 'resp_01',
					object: 'response',
					status: 'completed',
					model: 'qwen4',
					output: [{ type: 'message', role: 'assistant', content: [{ type: 'output_text', text: '1. Zero token fees...' }] }]
				}
			}
		],
		keywords: ['responses', 'openai', 'protocol']
	},
	{
		id: 'post-v1-images-generations',
		group: 'inference',
		method: 'POST',
		path: '/v1/images/generations',
		auth: 'public',
		summary: 'Generate images from a text prompt',
		description:
			'OpenAI-compatible image generation endpoint enforcing a strict Tier-1 image_out modality gate during auto model selection and routing to managed sdcpp or compatible diffusion slots.',
		params: ROUTING_HEADERS,
		bodyFields: [
			{ name: 'model', type: 'string', description: 'Image model alias or "auto" (defaults to "auto" with image_out modality gate).' },
			{ name: 'prompt', type: 'string', required: true, description: 'Text description of the desired image.' },
			{ name: 'size', type: 'string', description: 'Output dimensions (default "1024x1024", e.g. 512x512, 1024x1024).' },
			{ name: 'n', type: 'integer', description: 'Number of images to generate (default 1).' },
			{ name: 'response_format', type: '"b64_json" | "url"', description: 'Image payload format returned by the backend (default "b64_json").' }
		],
		sampleBody: {
			model: 'auto',
			prompt: 'Isometric 16-bit pixel-art server rack glowing emerald green',
			size: '512x512',
			n: 1
		},
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'OpenAI ImagesResponse payload.',
				example: {
					created: 1767225600,
					data: [{ b64_json: 'iVBORw0KGgoAAAANSUhEUgAA...' }]
				}
			},
			{ status: 400, label: 'Bad Request', description: 'No configured model satisfies the image_out modality gate.' }
		],
		keywords: ['images', 'generations', 'diffusion', 'sdcpp', 'flux', 'media', 'image_out']
	},
	{
		id: 'post-v1-3d-generations',
		group: 'inference',
		method: 'POST',
		path: '/v1/3d/generations',
		auth: 'public',
		summary: 'Generate 3D meshes from text or reference image (GLB/OBJ/PLY)',
		description:
			'Additive 3D asset generation endpoint enforcing a strict Tier-1 mesh_3d_out modality gate. Accepts application/json text-to-3D requests or binary-preserving multipart/form-data image-to-3D uploads (Stable Fast 3D, TripoSR, Trellis, Hunyuan3D), returning raw model/gltf-binary (.glb) bytes or b64_json.',
		params: ROUTING_HEADERS,
		bodyFields: [
			{ name: 'model', type: 'string', description: '3D mesh model alias or "auto" (enforces mesh_3d_out modality gate).' },
			{ name: 'prompt', type: 'string', description: 'Text description of the 3D asset (or conditioning caption for image-to-3D).' },
			{ name: 'image', type: 'binary (multipart) | base64', description: 'Optional reference image part for image-to-3D reconstruction.' },
			{ name: 'format', type: '"glb" | "obj" | "ply"', description: 'Target 3D mesh container format (default "glb").' }
		],
		sampleBody: {
			model: 'auto',
			prompt: 'Low-poly isometric sci-fi cargo crate with PBR UVs',
			format: 'glb'
		},
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Binary glTF 2.0 (.glb) mesh stream or JSON b64_json payload.',
				example: { created: 1767225600, format: 'glb', data: [{ b64_json: 'Z2xURgIAAAA...' }] }
			},
			{ status: 400, label: 'Bad Request', description: 'No configured model satisfies the mesh_3d_out modality gate.' }
		],
		keywords: ['3d', 'mesh', 'glb', 'gltf', 'triposr', 'sf3d', 'trellis', 'hunyuan3d', 'mesh_3d_out']
	},
	{
		id: 'post-v1-videos-generations',
		group: 'inference',
		method: 'POST',
		path: '/v1/videos/generations',
		auth: 'public',
		summary: 'Generate video clips from text or reference image',
		description:
			'Additive generative video endpoint enforcing a strict Tier-1 video_out modality gate across text-to-video and image-to-video backends (LTX-Video, Wan2.1, HunyuanVideo).',
		params: ROUTING_HEADERS,
		bodyFields: [
			{ name: 'model', type: 'string', description: 'Video model alias or "auto" (enforces video_out modality gate).' },
			{ name: 'prompt', type: 'string', required: true, description: 'Motion and scene prompt for video synthesis.' },
			{ name: 'duration_s', type: 'number', description: 'Optional clip duration in seconds (default 4).' }
		],
		sampleBody: {
			model: 'auto',
			prompt: 'Smooth turntable camera orbit around an emerald crystal sculpture',
			duration_s: 4
		},
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Video generation JSON response or binary video/mp4 payload.',
				example: { created: 1767225600, data: [{ b64_json: 'AAAAIGZ0eXBpc29t...' }] }
			},
			{ status: 400, label: 'Bad Request', description: 'No configured model satisfies the video_out modality gate.' }
		],
		keywords: ['videos', 'video', 'ltx-video', 'wan', 'hunyuanvideo', 'video_out']
	},
	{
		id: 'post-v1-audio-transcriptions',
		group: 'inference',
		method: 'POST',
		path: '/v1/audio/transcriptions',
		auth: 'public',
		summary: 'Transcribe speech audio to text (multipart or JSON)',
		description:
			'OpenAI-compatible automatic speech recognition (ASR) endpoint enforcing a strict Tier-1 audio_in modality gate. Accepts binary multipart/form-data file uploads (rewriting the model field in-flight without touching binary audio bytes) as well as application/json requests.',
		params: ROUTING_HEADERS,
		bodyFields: [
			{ name: 'file', type: 'binary (multipart) | base64', required: true, description: 'Audio file part (WAV, MP3, FLAC, OGG, WebM) in multipart/form-data.' },
			{ name: 'model', type: 'string', description: 'ASR model alias (e.g. whisper-large-v3-turbo) or "auto".' },
			{ name: 'language', type: 'string', description: 'Optional ISO-639-1 source language code (e.g. "en").' },
			{ name: 'prompt', type: 'string', description: 'Optional vocabulary or style hint.' },
			{ name: 'response_format', type: '"json" | "verbose_json" | "text" | "srt" | "vtt"', description: 'Transcript output format (default "json").' }
		],
		sampleBody: {
			model: 'auto',
			language: 'en',
			prompt: 'LocAIlity, GGUF, OpenUSD'
		},
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Transcribed text object.',
				example: { text: 'Route OpenUSD scene tasks to the calibrated local model.' }
			},
			{ status: 400, label: 'Bad Request', description: 'Empty body, missing multipart boundary, or no audio_in model configured.' }
		],
		keywords: ['audio', 'transcriptions', 'whisper', 'whispercpp', 'asr', 'speech-to-text', 'multipart', 'audio_in']
	},
	{
		id: 'post-v1-audio-translations',
		group: 'inference',
		method: 'POST',
		path: '/v1/audio/translations',
		auth: 'public',
		summary: 'Translate speech audio into English text',
		description:
			'OpenAI-compatible speech translation endpoint enforcing a strict Tier-1 audio_in modality gate and supporting binary-preserving multipart/form-data audio uploads or JSON payloads.',
		params: ROUTING_HEADERS,
		bodyFields: [
			{ name: 'file', type: 'binary (multipart) | base64', required: true, description: 'Source audio file part in multipart/form-data.' },
			{ name: 'model', type: 'string', description: 'ASR translation model alias or "auto".' },
			{ name: 'prompt', type: 'string', description: 'Optional English style or domain terminology hint.' }
		],
		sampleBody: {
			model: 'auto',
			prompt: 'Technical speech translation'
		},
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Translated English transcript object.',
				example: { text: 'All worker nodes completed binary synchronization.' }
			}
		],
		keywords: ['audio', 'translations', 'whisper', 'whispercpp', 'multipart', 'audio_in']
	},
	{
		id: 'post-v1-audio-speech',
		group: 'inference',
		method: 'POST',
		path: '/v1/audio/speech',
		auth: 'public',
		summary: 'Synthesize spoken audio from text (TTS)',
		description:
			'OpenAI-compatible text-to-speech endpoint enforcing a strict Tier-1 audio_out modality gate and streaming or buffering raw binary audio bytes back with upstream Content-Type preserved.',
		params: ROUTING_HEADERS,
		bodyFields: [
			{ name: 'model', type: 'string', description: 'TTS model alias or "auto" (enforces audio_out modality gate).' },
			{ name: 'input', type: 'string', required: true, description: 'Text to synthesize into spoken audio.' },
			{ name: 'voice', type: 'string', description: 'Voice preset identifier supported by the TTS runtime (default "alloy").' },
			{ name: 'response_format', type: '"mp3" | "wav" | "opus" | "flac" | "pcm"', description: 'Binary audio container format (default "wav").' },
			{ name: 'speed', type: 'number', description: 'Playback speed multiplier (default 1.0).' }
		],
		sampleBody: {
			model: 'auto',
			input: 'Local specialty calibration finished with zero cloud escalations.',
			voice: 'alloy',
			response_format: 'wav'
		},
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Binary audio stream (audio/wav, audio/mpeg, or audio/opus).',
				example: '<binary audio bytes>'
			}
		],
		keywords: ['audio', 'speech', 'tts', 'voice', 'media', 'audio_out']
	},
	{
		id: 'get-health',
		group: 'events',
		method: 'GET',
		path: '/health',
		auth: 'public',
		summary: 'Gateway liveness and atomic queue/slot counts',
		description:
			'Fast unauthenticated probe returning active gateway version, Admin API major version, configured slot and node counts, and atomic queued/running totals.',
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Health summary JSON.',
				example: {
					status: 'ok',
					version: '0.26.1',
					api_version: 1,
					slots: 3,
					queued: 0,
					running: 0,
					idle_timeout_s: 900,
					nodes: 1
				}
			}
		],
		keywords: ['health', 'liveness', 'status', 'version']
	},
	{
		id: 'get-openapi-json',
		group: 'events',
		method: 'GET',
		path: '/openapi.json',
		auth: 'public',
		summary: 'Download live OpenAPI 3.1.0 specification',
		description:
			'Returns the complete machine-readable OpenAPI 3.1.0 JSON contract for this gateway, populated with its active version and server origin.',
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'OpenAPI 3.1.0 JSON document.',
				example: { openapi: '3.1.0', info: { title: 'LocAIlity Gateway HTTP API', version: '0.27.0' } }
			}
		],
		keywords: ['openapi', 'swagger', 'schema', 'spec']
	},
	{
		id: 'get-llms-txt',
		group: 'events',
		method: 'GET',
		path: '/llms.txt',
		auth: 'public',
		summary: 'Download unified single-file LLM Markdown API reference',
		description:
			'Returns the entire Gateway HTTP API (base URL, auth posture, slot and worker UUID targeting, X-LOCAILITY-* headers, cURL quick-starts, and all inference, event bus, and admin endpoints) as a single Markdown document. Also served at /LLM.txt, /llm.txt, and /llms-full.txt.',
		responses: [
			{
				status: 200,
				label: 'Markdown (text/plain)',
				description: 'Unified single-file llms.txt Markdown API specification.',
				example:
					'# LocAIlity Gateway HTTP API (v0.27.0)\n\n> Unified single-file LLM and developer HTTP API reference for LocAIlity Gateway.\n\n## Base URL & Machine Discovery\n- Active Gateway Origin: `http://127.0.0.1:18765`\n- OpenAPI 3.1.0 JSON Specification: `http://127.0.0.1:18765/openapi.json`\n- Unified LLM Markdown Specification: `http://127.0.0.1:18765/llms.txt` (`/LLM.txt`)'
			}
		],
		keywords: ['llms.txt', 'LLM.txt', 'llms-full.txt', 'markdown', 'agent', 'prompt', 'spec']
	},
	{
		id: 'get-events',
		group: 'events',
		method: 'GET',
		path: '/events',
		transport: 'sse',
		auth: 'admin_bearer',
		summary: 'Stream lifecycle events over Server-Sent Events (SSE)',
		description:
			'Continuous text/event-stream feed of slot, queue, task, and worker node events. Supports replay from a sequence cursor via ?since=.',
		params: [
			{ name: 'types', in: 'query', type: 'string', description: 'Comma-separated event types or wildcards (e.g. slot.*,task.completed).' },
			{ name: 'model', in: 'query', type: 'string', description: 'Filter events to a specific model alias.' },
			{ name: 'node', in: 'query', type: 'string', description: 'Filter events to a specific node.' },
			{ name: 'since', in: 'query', type: 'integer', description: 'Replay buffered events strictly after this sequence number.' }
		],
		responses: [
			{
				status: 200,
				label: 'SSE Stream',
				description: 'Continuous text/event-stream of GatewayEvent JSON frames.',
				example: { seq: 42, type: 'slot.ready', slot: 'local-gpu', node: 'local', model: 'qwen4' }
			}
		],
		keywords: ['events', 'sse', 'stream', 'lifecycle']
	},
	{
		id: 'get-events-ws',
		group: 'events',
		method: 'GET',
		path: '/events/ws',
		transport: 'ws',
		auth: 'admin_bearer',
		summary: 'Stream lifecycle events over WebSocket',
		description: 'Upgrades to a WebSocket streaming live gateway lifecycle events with zero polling.',
		params: [
			{ name: 'types', in: 'query', type: 'string', description: 'Optional comma-separated event filter.' },
			{ name: 'since', in: 'query', type: 'integer', description: 'Optional replay cursor.' }
		],
		responses: [{ status: 101, label: 'Switching Protocols', description: 'WebSocket event stream established.' }],
		keywords: ['events', 'websocket', 'ws']
	},
	{
		id: 'get-events-wait',
		group: 'events',
		method: 'GET',
		path: '/events/wait',
		auth: 'admin_bearer',
		summary: 'Block until a gateway condition or event fires',
		description:
			'Long-poll wait endpoint backing llm-use wait and locaility_wait. Returns immediately when the condition is already met unless immediate=false.',
		params: [
			{ name: 'for', in: 'query', type: 'string', defaultVal: 'open', sampleVal: 'open', description: 'Condition alias (open, idle, ready, drained, done) or event type list.' },
			{ name: 'timeout', in: 'query', type: 'number', defaultVal: '5', sampleVal: '2', description: 'Maximum wait duration in seconds.' },
			{ name: 'model', in: 'query', type: 'string', description: 'Optional model filter.' },
			{ name: 'node', in: 'query', type: 'string', description: 'Optional node filter.' }
		],
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Condition satisfied immediately or by a matching event.',
				example: { satisfied: true, source: 'immediate', free_slots: 1, queued: 0 }
			},
			{ status: 408, label: 'Request Timeout', description: 'Timeout elapsed before condition was met.' }
		],
		keywords: ['wait', 'events', 'idle', 'open', 'drained']
	}
];
