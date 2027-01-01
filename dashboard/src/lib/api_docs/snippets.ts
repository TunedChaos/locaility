// dashboard/src/lib/api_docs/snippets.ts
// Multi-language request snippet builders (cURL, TypeScript fetch, Python / OpenAI SDK) for API docs.

import type { ApiEndpointDef } from './types.ts';

export function resolveEndpointPath(
	ep: ApiEndpointDef,
	pathValues: Record<string, string> = {},
	queryValues: Record<string, string> = {}
): string {
	let resolved = ep.path;
	for (const p of ep.params ?? []) {
		if (p.in !== 'path') continue;
		const val = (pathValues[p.name] ?? p.sampleVal ?? p.name).trim() || p.name;
		resolved = resolved.replace(`{${p.name}}`, encodeURIComponent(val));
	}
	const qParams = new URLSearchParams();
	for (const p of ep.params ?? []) {
		if (p.in !== 'query') continue;
		const val = (queryValues[p.name] ?? p.sampleVal ?? '').trim();
		if (val) qParams.set(p.name, val);
	}
	const qs = qParams.toString();
	return qs ? `${resolved}?${qs}` : resolved;
}

export function buildCurlSnippet(
	ep: ApiEndpointDef,
	origin: string,
	pathValues: Record<string, string> = {},
	queryValues: Record<string, string> = {},
	customBodyText?: string
): string {
	const base = (origin || 'http://127.0.0.1:18765').replace(/\/+$/, '');
	const rel = resolveEndpointPath(ep, pathValues, queryValues);
	if (ep.transport === 'ws') {
		const wsBase = base.replace(/^http/i, 'ws');
		return `# Connect with websocat or any WebSocket client:\nwebsocat -H "Authorization: Bearer $LOCAILITY_ADMIN_TOKEN" "${wsBase}${rel}"`;
	}

	if (ep.path === '/v1/audio/transcriptions' || ep.path === '/v1/audio/translations') {
		return [
			`curl -sS -X POST "${base}${rel}"`,
			`  -H "X-LOCAILITY-Agent: my-app"`,
			`  -F "model=auto"`,
			`  -F "file=@sample.wav"`
		].join(' \\\n');
	}

	const lines: string[] = [];
	const streamFlag = ep.transport === 'sse' ? '-N ' : '';
	const methodFlag = ep.method === 'GET' ? '' : `-X ${ep.method} `;
	lines.push(`curl -sS ${streamFlag}${methodFlag}"${base}${rel}"`);

	if (ep.auth === 'admin_bearer') {
		lines.push('  -H "Authorization: Bearer $LOCAILITY_ADMIN_TOKEN"');
	}
	if (ep.path.startsWith('/v1/')) {
		lines.push('  -H "X-LOCAILITY-Agent: my-app"');
	}

	const hasBody = ep.method === 'POST' && (ep.sampleBody !== undefined || Boolean(customBodyText));
	if (hasBody) {
		lines.push('  -H "Content-Type: application/json"');
		const rawBody =
			customBodyText && customBodyText.trim()
				? customBodyText.trim()
				: JSON.stringify(ep.sampleBody ?? {}, null, 2);
		const indented = rawBody
			.split('\n')
			.map((line, idx) => (idx === 0 ? line : `  ${line}`))
			.join('\n');
		lines.push(`  -d '${indented.replace(/'/g, "'\\''")}'`);
	}

	return lines.join(' \\\n');
}

export function buildFetchSnippet(
	ep: ApiEndpointDef,
	origin: string,
	pathValues: Record<string, string> = {},
	queryValues: Record<string, string> = {},
	customBodyText?: string
): string {
	const base = (origin || 'http://127.0.0.1:18765').replace(/\/+$/, '');
	const rel = resolveEndpointPath(ep, pathValues, queryValues);
	if (ep.transport === 'ws') {
		const wsBase = base.replace(/^http/i, 'ws');
		return [
			`const ws = new WebSocket('${wsBase}${rel}');`,
			`ws.addEventListener('message', (ev) => {`,
			`  console.log(JSON.parse(ev.data));`,
			`});`
		].join('\n');
	}

	const headers: Record<string, string> = {};
	if (ep.auth === 'admin_bearer') {
		headers['Authorization'] = 'Bearer <LOCAILITY_ADMIN_TOKEN>';
	}
	const hasBody = ep.method === 'POST' && (ep.sampleBody !== undefined || Boolean(customBodyText));
	if (hasBody) {
		headers['Content-Type'] = 'application/json';
	}

	const bodyExpr = hasBody
		? customBodyText && customBodyText.trim()
			? customBodyText.trim()
			: JSON.stringify(ep.sampleBody ?? {}, null, 2)
		: null;

	const lines: string[] = [`const res = await fetch('${base}${rel}', {`, `  method: '${ep.method}'`];
	if (Object.keys(headers).length > 0) {
		const hJson = JSON.stringify(headers, null, 4)
			.split('\n')
			.map((l, idx) => (idx === 0 ? l : `  ${l}`))
			.join('\n');
		lines[lines.length - 1] += ',';
		lines.push(`  headers: ${hJson}`);
	}
	if (bodyExpr) {
		lines[lines.length - 1] += ',';
		const bIndented = bodyExpr
			.split('\n')
			.map((l, idx) => (idx === 0 ? l : `  ${l}`))
			.join('\n');
		lines.push(`  body: JSON.stringify(${bIndented})`);
	}
	lines.push('});');
	const isBinaryMedia =
		ep.path === '/v1/3d/generations' ||
		ep.path === '/v1/videos/generations' ||
		ep.path === '/v1/audio/speech';
	lines.push(
		ep.transport === 'sse'
			? 'console.log(res.status, res.body); // Read ReadableStream SSE chunks'
			: isBinaryMedia
				? "const isJson = (res.headers.get('content-type') ?? '').includes('application/json');\nconst data = isJson ? await res.json() : await res.arrayBuffer();\nconsole.log(res.status, data);"
				: 'const data = await res.json();\nconsole.log(res.status, data);'
	);
	return lines.join('\n');
}

export function buildSdkSnippet(
	ep: ApiEndpointDef,
	origin: string,
	pathValues: Record<string, string> = {},
	queryValues: Record<string, string> = {}
): { label: string; code: string } {
	const base = (origin || 'http://127.0.0.1:18765').replace(/\/+$/, '');
	if (
		ep.path === '/v1/chat/completions' ||
		ep.path === '/v1/models' ||
		ep.path === '/v1/embeddings' ||
		ep.path === '/v1/responses' ||
		ep.path === '/v1/images/generations' ||
		ep.path === '/v1/audio/transcriptions' ||
		ep.path === '/v1/audio/translations' ||
		ep.path === '/v1/audio/speech'
	) {
		const sdkCall =
			ep.path === '/v1/models'
				? `const list = await client.models.list();\nconsole.log(list.data);`
				: ep.path === '/v1/embeddings'
					? `const emb = await client.embeddings.create({ model: 'embed', input: 'hello' });\nconsole.log(emb.data[0].embedding.length);`
					: ep.path === '/v1/responses'
						? `const resp = await client.responses.create({ model: 'auto', input: 'Hello!' });\nconsole.log(resp.output_text);`
						: ep.path === '/v1/images/generations'
							? `const img = await client.images.generate({ model: 'auto', prompt: 'Pixel-art server rack', size: '512x512' });\nconsole.log(img.data?.[0]);`
							: ep.path === '/v1/audio/transcriptions'
								? `import fs from 'node:fs';\nconst tx = await client.audio.transcriptions.create({ model: 'auto', file: fs.createReadStream('sample.wav') });\nconsole.log(tx.text);`
								: ep.path === '/v1/audio/translations'
									? `import fs from 'node:fs';\nconst tr = await client.audio.translations.create({ model: 'auto', file: fs.createReadStream('sample.wav') });\nconsole.log(tr.text);`
									: ep.path === '/v1/audio/speech'
										? `const speech = await client.audio.speech.create({ model: 'auto', voice: 'alloy', input: 'Hello from local TTS!' });\nconst bytes = Buffer.from(await speech.arrayBuffer());\nconsole.log(bytes.length);`
										: `const completion = await client.chat.completions.create({\n  model: 'auto:code',\n  messages: [{ role: 'user', content: 'Hello from OpenAI SDK!' }]\n});\nconsole.log(completion.choices[0]?.message?.content);`;
		return {
			label: 'OpenAI SDK (JS)',
			code: [
				`import OpenAI from 'openai';`,
				``,
				`const client = new OpenAI({`,
				`  baseURL: '${base}/v1',`,
				`  apiKey: 'locaility-local',`,
				`  defaultHeaders: { 'X-LOCAILITY-Agent': 'my-app' }`,
				`});`,
				``,
				sdkCall
			].join('\n')
		};
	}
	if (ep.path === '/v1/messages') {
		return {
			label: 'Anthropic SDK (JS)',
			code: [
				`import Anthropic from '@anthropic-ai/sdk';`,
				``,
				`const anthropic = new Anthropic({`,
				`  baseURL: '${base}',`,
				`  apiKey: 'locaility-local'`,
				`});`,
				``,
				`const msg = await anthropic.messages.create({`,
				`  model: 'auto:code',`,
				`  max_tokens: 1024,`,
				`  messages: [{ role: 'user', content: 'Hello via Anthropic protocol!' }]`,
				`});`,
				`console.log(msg.content);`
			].join('\n')
		};
	}
	const rel = resolveEndpointPath(ep, pathValues, queryValues);
	return {
		label: 'Rust (reqwest)',
		code: [
			`let client = reqwest::Client::new();`,
			`let resp = client`,
			`    .${ep.method.toLowerCase()}("${base}${rel}")`,
			ep.auth === 'admin_bearer'
				? `    .bearer_auth(std::env::var("LOCAILITY_ADMIN_TOKEN")?)`
				: `    // Public endpoint (no bearer token required on loopback)`,
			ep.method === 'POST' && ep.sampleBody
				? `    .json(&serde_json::json!(${JSON.stringify(ep.sampleBody)}))`
				: `    // No JSON request body`,
			`    .send()`,
			`    .await?;`,
			`println!("HTTP {}", resp.status());`
		].join('\n')
	};
}
