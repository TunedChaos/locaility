// dashboard/src/lib/api_docs/catalog_control.ts
// Control Plane (/admin/control/*, /admin/nodes/{name}/control/*) and Webhooks (/admin/webhooks*).

import type { ApiEndpointDef } from './types.ts';

export const CONTROL_AND_WEBHOOK_ENDPOINTS: readonly ApiEndpointDef[] = [
	{
		id: 'get-admin-control-state',
		group: 'control_plane',
		method: 'GET',
		path: '/admin/control/state',
		auth: 'admin_bearer',
		summary: 'Read secret-scrubbed config, field tiers, locks, and backups',
		description: 'Returns the live scrubbed config.json, progressive setup options, operator preferences, mutability tiers, active execution locks, staged actions, and timestamped backups.',
		responses: [{ status: 200, label: 'OK', description: 'Complete Control Panel state snapshot.' }]
	},
	{
		id: 'post-admin-control-config',
		group: 'control_plane',
		method: 'POST',
		path: '/admin/control/config',
		auth: 'admin_bearer',
		summary: 'Validate, dry-run, apply, or stage a typed config patch',
		description: 'Applies dotted-path patches, setup options, and preferences with schema validation (including unique slot names and UUID format), automatic backup, and stage_when_idle support.',
		bodyFields: [
			{ name: 'dry_run', type: 'boolean', description: 'Preview leaf diffs and lock checks without writing disk (defaults to true when omitted).' },
			{ name: 'mode', type: '"immediate" | "stage_when_idle"', description: 'Apply immediately or queue for the next idle window.' },
			{ name: 'patch', type: 'Record<string, unknown>', description: 'Dotted config path map (e.g. {"gateway.idle_timeout_s": 600}).' }
		],
		sampleBody: { dry_run: true, mode: 'immediate', patch: { 'gateway.idle_timeout_s': 900 } },
		responses: [{ status: 200, label: 'OK', description: 'Diff preview, applied receipt, or staged action ID.' }]
	},
	{
		id: 'post-admin-control-staged-cancel',
		group: 'control_plane',
		method: 'POST',
		path: '/admin/control/staged/{id}/cancel',
		auth: 'admin_bearer',
		summary: 'Cancel a staged idle mutation',
		description: 'Cancels pending staged action {id} before an idle window executes it.',
		params: [{ name: 'id', in: 'path', type: 'string', required: true, sampleVal: 'stg-1', description: 'Staged action ID.' }],
		sampleBody: {},
		responses: [{ status: 200, label: 'OK', description: 'Staged action cancelled.' }]
	},
	{
		id: 'post-admin-control-backups-restore',
		group: 'control_plane',
		method: 'POST',
		path: '/admin/control/backups/restore',
		auth: 'admin_bearer',
		summary: 'Restore a timestamped config.json backup',
		description: 'Validates and restores a named config backup file from the gateway state directory.',
		bodyFields: [
			{ name: 'name', type: 'string', required: true, description: 'Backup filename from GET /admin/control/state.' },
			{ name: 'dry_run', type: 'boolean', description: 'Preview diff without writing disk.' }
		],
		sampleBody: { name: 'config.json.bak.1735680000', dry_run: true },
		responses: [{ status: 200, label: 'OK', description: 'Backup restore preview or result.' }]
	},
	{
		id: 'get-admin-control-db',
		group: 'control_plane',
		method: 'GET',
		path: '/admin/control/db',
		auth: 'admin_bearer',
		summary: 'Inspect SQLite database sizes, row counts, and retention',
		description: 'Reports file/page metrics and table row counts for locaility.db and queue.db.',
		responses: [{ status: 200, label: 'OK', description: 'SQLite health and retention snapshot.' }]
	},
	{
		id: 'post-admin-control-db',
		group: 'control_plane',
		method: 'POST',
		path: '/admin/control/db',
		auth: 'admin_bearer',
		summary: 'Run non-destructive SQLite compaction or retention rollup',
		description: 'Runs safe maintenance operations (integrity_check, prune_retention, compact).',
		bodyFields: [{ name: 'action', type: 'string', required: true, description: 'Database maintenance action.' }],
		sampleBody: { action: 'integrity_check', dry_run: false },
		responses: [{ status: 200, label: 'OK', description: 'Maintenance result.' }]
	},
	{
		id: 'get-admin-control-models',
		group: 'control_plane',
		method: 'GET',
		path: '/admin/control/models',
		auth: 'admin_bearer',
		summary: 'Inspect model inventory, prune candidates, and downloads',
		description: 'Returns installed models, scorecard-protected prune recommendations, and active download jobs.',
		responses: [{ status: 200, label: 'OK', description: 'Control Plane model inventory.' }]
	},
	{
		id: 'post-admin-control-models',
		group: 'control_plane',
		method: 'POST',
		path: '/admin/control/models',
		auth: 'admin_bearer',
		summary: 'Download, register, remove, or prune models',
		description: 'Executes model management operations with dry-run previews and sole-capability safeguards.',
		bodyFields: [{ name: 'action', type: 'string', required: true, description: 'Action (plan_download, start_download, remove, prune).' }],
		sampleBody: { action: 'prune', dry_run: true },
		responses: [{ status: 200, label: 'OK', description: 'Model action preview or result.' }]
	},
	{
		id: 'post-admin-control-nodes',
		group: 'control_plane',
		method: 'POST',
		path: '/admin/control/nodes',
		auth: 'admin_bearer',
		summary: 'Add, edit, drain, rotate token, update, or remove worker nodes',
		description: 'Runs coordinator worker management operations (including BatchMode SSH provisioning, descriptive worker-* slot assignment, UUID stamping, and 3-step token rotation).',
		bodyFields: [
			{ name: 'action', type: 'string', required: true, description: 'Action (add, edit, remove, rotate_token, update).' },
			{ name: 'name', type: 'string', required: true, description: 'Worker node name.' },
			{ name: 'dry_run', type: 'boolean', description: 'Preview without mutating config or SSH host.' }
		],
		sampleBody: { action: 'edit', name: 'worker-a', enabled: true, dry_run: true },
		responses: [{ status: 200, label: 'OK', description: 'Worker lifecycle action outcome.' }]
	},
	{
		id: 'get-admin-control-system',
		group: 'control_plane',
		method: 'GET',
		path: '/admin/control/system',
		auth: 'admin_bearer',
		summary: 'Inspect doctor checks, rules/hooks audit, harnesses, and services',
		description: 'Returns locaility doctor results, agent rules/hooks installation status, coding harnesses, and systemd/launchd service status.',
		responses: [{ status: 200, label: 'OK', description: 'System control diagnostic snapshot.' }]
	},
	{
		id: 'post-admin-control-system',
		group: 'control_plane',
		method: 'POST',
		path: '/admin/control/system',
		auth: 'admin_bearer',
		summary: 'Manage rules, hooks, MCP clients, harnesses, and services',
		description: 'Runs sanctioned system control operations (hooks_audit, rules_install, mcp_install, service_restart).',
		bodyFields: [{ name: 'action', type: 'string', required: true, description: 'System control action.' }],
		sampleBody: { action: 'hooks_audit', dry_run: true },
		responses: [{ status: 200, label: 'OK', description: 'System action output.' }]
	},
	{
		id: 'get-admin-nodes-name-control-state',
		group: 'control_plane',
		method: 'GET',
		path: '/admin/nodes/{name}/control/state',
		auth: 'admin_bearer',
		summary: 'Read scrubbed config and locks from remote worker {name}',
		description: 'Fetches signed /control/state from worker {name} with worker identity verification.',
		params: [{ name: 'name', in: 'path', type: 'string', required: true, sampleVal: 'worker-a', description: 'Worker node name.' }],
		responses: [{ status: 200, label: 'OK', description: 'Remote worker control state.' }]
	},
	{
		id: 'post-admin-nodes-name-control-config',
		group: 'control_plane',
		method: 'POST',
		path: '/admin/nodes/{name}/control/config',
		auth: 'admin_bearer',
		summary: 'Validate, apply, or stage config patch on worker {name}',
		description: 'Applies a signed config patch on worker {name} (host binary/arg paths require --allow-remote-host-priv on the worker).',
		params: [{ name: 'name', in: 'path', type: 'string', required: true, sampleVal: 'worker-a', description: 'Worker node name.' }],
		sampleBody: { dry_run: true, patch: { nice: 5 } },
		responses: [{ status: 200, label: 'OK', description: 'Remote config diff or apply result.' }]
	},
	{
		id: 'post-admin-nodes-name-control-backups-restore',
		group: 'control_plane',
		method: 'POST',
		path: '/admin/nodes/{name}/control/backups/restore',
		auth: 'admin_bearer',
		summary: 'Restore a config backup on remote worker {name}',
		description: 'Restores a timestamped config.json backup on worker {name}.',
		params: [{ name: 'name', in: 'path', type: 'string', required: true, sampleVal: 'worker-a', description: 'Worker node name.' }],
		sampleBody: { name: 'config.json.bak.1735680000', dry_run: true },
		responses: [{ status: 200, label: 'OK', description: 'Remote backup restore result.' }]
	},
	{
		id: 'get-admin-nodes-name-control-models',
		group: 'control_plane',
		method: 'GET',
		path: '/admin/nodes/{name}/control/models',
		auth: 'admin_bearer',
		summary: 'Inspect model inventory and prune candidates on worker {name}',
		description: 'Proxies signed /control/models inspection to worker {name}.',
		params: [{ name: 'name', in: 'path', type: 'string', required: true, sampleVal: 'worker-a', description: 'Worker node name.' }],
		responses: [{ status: 200, label: 'OK', description: 'Remote worker model management state.' }]
	},
	{
		id: 'post-admin-nodes-name-control-models',
		group: 'control_plane',
		method: 'POST',
		path: '/admin/nodes/{name}/control/models',
		auth: 'admin_bearer',
		summary: 'Manage or prune models on remote worker {name}',
		description: 'Runs signed model prune or removal on worker {name}.',
		params: [{ name: 'name', in: 'path', type: 'string', required: true, sampleVal: 'worker-a', description: 'Worker node name.' }],
		sampleBody: { action: 'prune', dry_run: true },
		responses: [{ status: 200, label: 'OK', description: 'Remote model operation result.' }]
	},
	{
		id: 'get-admin-nodes-name-control-system',
		group: 'control_plane',
		method: 'GET',
		path: '/admin/nodes/{name}/control/system',
		auth: 'admin_bearer',
		summary: 'Inspect runtime and service diagnostics on worker {name}',
		description: 'Proxies signed /control/system inspection to worker {name}.',
		params: [{ name: 'name', in: 'path', type: 'string', required: true, sampleVal: 'worker-a', description: 'Worker node name.' }],
		responses: [{ status: 200, label: 'OK', description: 'Remote worker system diagnostics.' }]
	},
	{
		id: 'post-admin-nodes-name-control-service-restart',
		group: 'control_plane',
		method: 'POST',
		path: '/admin/nodes/{name}/control/service/restart',
		auth: 'admin_bearer',
		summary: 'Restart locaility-node service on worker {name}',
		description: 'Restarts the remote worker service when idle (or stages restart when stage_when_idle is requested).',
		params: [{ name: 'name', in: 'path', type: 'string', required: true, sampleVal: 'worker-a', description: 'Worker node name.' }],
		sampleBody: { mode: 'stage_when_idle' },
		responses: [{ status: 200, label: 'OK', description: 'Remote restart status.' }]
	},
	{
		id: 'get-admin-webhooks',
		group: 'control_plane',
		method: 'GET',
		path: '/admin/webhooks',
		auth: 'admin_bearer',
		summary: 'List outbound event webhooks',
		description: 'Returns static and runtime webhook registrations (secret token values are never echoed).',
		responses: [{ status: 200, label: 'OK', description: 'Configured and runtime webhooks.', example: { webhooks: [] } }]
	},
	{
		id: 'post-admin-webhooks',
		group: 'control_plane',
		method: 'POST',
		path: '/admin/webhooks',
		auth: 'admin_bearer',
		summary: 'Register a runtime outbound event webhook',
		description: 'Registers an HTTP POST webhook receiver validated against gateway.webhook_allowed_hosts.',
		bodyFields: [
			{ name: 'id', type: 'string', required: true, description: 'Unique webhook identifier.' },
			{ name: 'url', type: 'string', required: true, description: 'Target receiver URL (loopback or allowlisted host).' },
			{ name: 'events', type: 'string[]', description: 'Subscribed event types or wildcards (empty subscribes to all).' }
		],
		sampleBody: { id: 'local-ci-hook', url: 'http://127.0.0.1:9000/hook', events: ['slot.*', 'task.*'] },
		responses: [{ status: 200, label: 'OK', description: 'Registered webhook metadata.' }]
	},
	{
		id: 'delete-admin-webhooks-id',
		group: 'control_plane',
		method: 'DELETE',
		path: '/admin/webhooks/{id}',
		auth: 'admin_bearer',
		summary: 'Delete a runtime outbound webhook',
		description: 'Removes runtime webhook registration {id}.',
		params: [{ name: 'id', in: 'path', type: 'string', required: true, sampleVal: 'local-ci-hook', description: 'Webhook ID.' }],
		responses: [{ status: 200, label: 'OK', description: 'Webhook removed.', example: { removed: true } }]
	},
	{
		id: 'get-admin-licenses',
		group: 'control_plane',
		method: 'GET',
		path: '/admin/licenses',
		auth: 'admin_bearer',
		summary: 'Inspect project licenses, model attributions, and third-party notices',
		description:
			'Returns LocAIlity dual-license terms, active model required attributions, installed harness licenses, upstream dataset credits, liability disclaimers, and compiled third-party dependency notices.',
		params: [
			{ name: 'active', in: 'query', type: 'boolean', description: 'Filter to currently configured models and installed harnesses.' },
			{ name: 'third_party', in: 'query', type: 'boolean', description: 'Include full compiled THIRD_PARTY_NOTICES.md text.' }
		],
		responses: [
			{
				status: 200,
				label: 'OK',
				description: 'Structured license, attribution, and disclaimer report.',
				example: { project_license: 'AGPL-3.0-or-later / Commercial', active_required_notices: [] }
			}
		],
		keywords: ['licenses', 'attributions', 'credits', 'spdx', 'notices', 'disclaimer']
	}
];
