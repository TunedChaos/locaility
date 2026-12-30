// dashboard/src/lib/api/client.ts
import type { ExecutionLock } from '../types/control';

export const ADMIN_TOKEN_KEY = 'locaility_admin_token';

export type ApiResult<T> =
	| {
			ok: true;
			status: number;
			data: T;
	  }
	| {
			ok: false;
			status: number;
			code?: string;
			message: string;
			blockingLocks?: ExecutionLock[];
			raw?: unknown;
	  };

type AuthErrorListener = (status: number) => void;

const authErrorListeners = new Set<AuthErrorListener>();

export function onAuthError(listener: AuthErrorListener): () => void {
	authErrorListeners.add(listener);
	return () => {
		authErrorListeners.delete(listener);
	};
}

function notifyAuthError(status: number): void {
	for (const cb of authErrorListeners) {
		try {
			cb(status);
		} catch {
			// Ignore listener exceptions so API calls stay resilient.
		}
	}
}

export function getAdminToken(): string {
	if (typeof window === 'undefined') return '';
	try {
		return localStorage.getItem(ADMIN_TOKEN_KEY)?.trim() ?? '';
	} catch {
		return '';
	}
}

export function setAdminToken(token: string): void {
	if (typeof window === 'undefined') return;
	const clean = token.trim();
	try {
		if (clean) {
			localStorage.setItem(ADMIN_TOKEN_KEY, clean);
		} else {
			localStorage.removeItem(ADMIN_TOKEN_KEY);
		}
	} catch {
		// Ignore storage quota / private mode failures.
	}
}

function buildHeaders(withJsonContentType: boolean): Record<string, string> {
	const headers: Record<string, string> = {};
	const token = getAdminToken();
	if (token) {
		headers['Authorization'] = `Bearer ${token}`;
	}
	if (withJsonContentType) {
		headers['Content-Type'] = 'application/json';
	}
	return headers;
}

async function requestJson<T>(
	method: 'GET' | 'POST' | 'DELETE',
	path: string,
	body?: unknown
): Promise<ApiResult<T>> {
	const isMutating = method === 'POST' || method === 'DELETE';
	const headers = buildHeaders(isMutating);
	const init: RequestInit = {
		method,
		headers
	};
	if (isMutating) {
		init.body = JSON.stringify(body ?? {});
	}

	let resp: Response;
	try {
		resp = await fetch(path, init);
	} catch (err) {
		return {
			ok: false,
			status: 0,
			code: 'network_error',
			message: err instanceof Error ? err.message : String(err)
		};
	}

	let parsed: unknown = null;
	const text = await resp.text();
	if (text) {
		try {
			parsed = JSON.parse(text);
		} catch {
			parsed = text;
		}
	}

	if (resp.status === 401) {
		notifyAuthError(401);
	}

	if (resp.ok) {
		return {
			ok: true,
			status: resp.status,
			data: parsed as T
		};
	}

	const obj =
		parsed && typeof parsed === 'object' ? (parsed as Record<string, unknown>) : undefined;
	const errObj =
		obj?.error && typeof obj.error === 'object'
			? (obj.error as Record<string, unknown>)
			: undefined;
	const code =
		typeof errObj?.code === 'string'
			? errObj.code
			: typeof obj?.code === 'string'
				? obj.code
				: undefined;
	const message =
		typeof errObj?.message === 'string'
			? errObj.message
			: typeof obj?.message === 'string'
				? obj.message
				: `HTTP ${resp.status}`;
	const blockingLocks = Array.isArray(obj?.blocking_locks)
		? (obj.blocking_locks as ExecutionLock[])
		: undefined;

	return {
		ok: false,
		status: resp.status,
		code,
		message,
		blockingLocks,
		raw: parsed
	};
}

export function apiGet<T>(path: string): Promise<ApiResult<T>> {
	return requestJson<T>('GET', path);
}

export function apiPost<T>(path: string, body?: unknown): Promise<ApiResult<T>> {
	return requestJson<T>('POST', path, body);
}

export function apiDelete<T>(path: string, body?: unknown): Promise<ApiResult<T>> {
	return requestJson<T>('DELETE', path, body);
}
