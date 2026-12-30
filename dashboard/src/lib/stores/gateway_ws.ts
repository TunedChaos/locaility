// dashboard/src/lib/stores/gateway_ws.ts
import { getAdminToken } from '../api/client.ts';
import type { EnergyRange } from '../types/energy';
import type { HistoryRange, WsLiveMessage, WsSnapshotMessage } from '../types/gateway';
import { ALL_ENERGY_RANGES, ALL_HISTORY_RANGES } from '../utils/format.ts';

export const HISTORY_RANGE_KEY = 'locaility_dash_range';
export const VISIBLE_RANGES_KEY = 'locaility_dash_visible_ranges';
export const ENERGY_RANGE_KEY = 'locaility.energy.range';

export function readStoredVisibleRanges(): HistoryRange[] {
	if (typeof window === 'undefined') return [...ALL_HISTORY_RANGES];
	try {
		const parsed: unknown = JSON.parse(localStorage.getItem(VISIBLE_RANGES_KEY) || 'null');
		if (Array.isArray(parsed) && parsed.length > 0) {
			const filtered = ALL_HISTORY_RANGES.filter((r) => parsed.includes(r));
			if (filtered.length > 0) return [...filtered];
		}
	} catch {
		// Ignore storage errors.
	}
	return [...ALL_HISTORY_RANGES];
}

export function readStoredHistoryRange(visible: readonly HistoryRange[]): HistoryRange {
	if (typeof window === 'undefined') return '1h';
	try {
		const raw = localStorage.getItem(HISTORY_RANGE_KEY);
		if (raw && (ALL_HISTORY_RANGES as readonly string[]).includes(raw)) {
			const candidate = raw as HistoryRange;
			if (visible.includes(candidate)) return candidate;
		}
	} catch {
		// Ignore storage errors.
	}
	return visible.includes('1h') ? '1h' : visible[visible.length - 1];
}

export function readStoredEnergyRange(): EnergyRange {
	if (typeof window === 'undefined') return 'today';
	try {
		const raw = localStorage.getItem(ENERGY_RANGE_KEY);
		if (raw && (ALL_ENERGY_RANGES as readonly string[]).includes(raw)) {
			return raw as EnergyRange;
		}
	} catch {
		// Ignore storage errors.
	}
	return 'today';
}

export function writeLocalStorage(key: string, value: string): void {
	if (typeof window === 'undefined') return;
	try {
		localStorage.setItem(key, value);
	} catch {
		// Ignore storage errors.
	}
}

export interface WsTransportCallbacks {
	onSnapshot: (msg: WsSnapshotMessage) => void;
	onLive: (msg: WsLiveMessage) => void;
	onUnauthorized: () => void;
	onDisconnected: () => void;
	onUnsupported: () => void;
}

export class GatewayWsTransport {
	private ws: WebSocket | null = null;
	private retryMs = 1000;
	private retryTimer: ReturnType<typeof setTimeout> | null = null;
	private watchdogTimer: ReturnType<typeof setInterval> | null = null;
	private lastMessageAt = 0;
	private unauthorizedHalted = false;
	private readonly cb: WsTransportCallbacks;

	constructor(callbacks: WsTransportCallbacks) {
		this.cb = callbacks;
	}

	isUnauthorizedHalted(): boolean {
		return this.unauthorizedHalted;
	}

	clearUnauthorizedHalt(): void {
		this.unauthorizedHalted = false;
		this.retryMs = 1000;
		if (this.retryTimer !== null) {
			clearTimeout(this.retryTimer);
			this.retryTimer = null;
		}
	}

	startWatchdog(): void {
		this.stopWatchdog();
		this.watchdogTimer = setInterval(() => {
			if (
				this.ws &&
				this.ws.readyState === WebSocket.OPEN &&
				Date.now() - this.lastMessageAt > 45_000
			) {
				try {
					this.ws.close();
				} catch {
					// Ignore close error.
				}
			}
		}, 15_000);
	}

	stopWatchdog(): void {
		if (this.watchdogTimer !== null) {
			clearInterval(this.watchdogTimer);
			this.watchdogTimer = null;
		}
	}

	resetBackoff(): void {
		this.retryMs = 1000;
	}

	connect(): void {
		if (typeof window === 'undefined' || document.hidden || this.unauthorizedHalted) return;
		if (typeof window.WebSocket !== 'function') {
			this.cb.onUnsupported();
			return;
		}
		if (
			this.ws &&
			(this.ws.readyState === WebSocket.CONNECTING ||
				this.ws.readyState === WebSocket.OPEN)
		) {
			return;
		}

		let sock: WebSocket;
		try {
			const proto = window.location.protocol === 'https:' ? 'wss://' : 'ws://';
			sock = new window.WebSocket(`${proto}${window.location.host}/dashboard/ws`);
		} catch {
			this.cb.onDisconnected();
			this.scheduleReconnect();
			return;
		}

		this.ws = sock;
		sock.onopen = () => {
			this.lastMessageAt = Date.now();
			const token = getAdminToken();
			if (token) {
				sock.send(JSON.stringify({ token }));
			}
		};

		sock.onmessage = (ev) => {
			this.lastMessageAt = Date.now();
			let parsed: Record<string, unknown>;
			try {
				parsed = JSON.parse(String(ev.data)) as Record<string, unknown>;
			} catch {
				return;
			}
			const msgType = parsed.type;
			if (msgType === 'snapshot') {
				this.unauthorizedHalted = false;
				this.retryMs = 1000;
				this.cb.onSnapshot(parsed as unknown as WsSnapshotMessage);
			} else if (msgType === 'live') {
				this.cb.onLive(parsed as unknown as WsLiveMessage);
			} else if (msgType === 'error') {
				if (parsed.error === 'unauthorized') {
					this.unauthorizedHalted = true;
					if (this.retryTimer !== null) {
						clearTimeout(this.retryTimer);
						this.retryTimer = null;
					}
					this.cb.onUnauthorized();
				}
				try {
					sock.close();
				} catch {
					// Ignore close error.
				}
			}
		};

		sock.onclose = () => {
			if (this.ws !== sock) return;
			this.ws = null;
			this.cb.onDisconnected();
			if (!this.unauthorizedHalted) {
				this.scheduleReconnect();
			}
		};

		sock.onerror = () => {
			try {
				sock.close();
			} catch {
				// Ignore close error.
			}
		};
	}

	close(): void {
		if (this.retryTimer !== null) {
			clearTimeout(this.retryTimer);
			this.retryTimer = null;
		}
		if (this.ws) {
			const sock = this.ws;
			this.ws = null;
			try {
				sock.close();
			} catch {
				// Ignore close error.
			}
		}
	}

	private scheduleReconnect(): void {
		if (this.retryTimer !== null || this.unauthorizedHalted) return;
		if (typeof document !== 'undefined' && document.hidden) return;
		const wait = this.retryMs;
		this.retryMs = Math.min(this.retryMs * 2, 30_000);
		this.retryTimer = setTimeout(() => {
			this.retryTimer = null;
			this.connect();
		}, wait);
	}
}
