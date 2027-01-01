// dashboard/src/lib/utils/nav_badges.ts
import { ALL_API_ENDPOINTS } from '../api_docs/index.ts';
import { PRIMARY_ROUTES, type PrimaryRouteKey, type PrimaryRoutePath } from './nav_catalog.ts';
import { effectiveQueuedCount } from './format.ts';

export type NavBadgeTone = 'neutral' | 'info' | 'warning' | 'error';

export interface ActivePrimaryNavItem {
	readonly key: PrimaryRouteKey;
	readonly label: string;
	readonly shortLabel: string;
	readonly href: string;
	readonly active: boolean;
	readonly badge: string | number | null;
	readonly badgeTone: NavBadgeTone;
}

export interface PrimaryNavBadgeInputs {
	readonly pathname: string;
	readonly resolveHref: (path: PrimaryRoutePath) => string;
	readonly liveActive: number;
	readonly healthQueued: number | null | undefined;
	readonly liveUpcomingCount: number | null | undefined;
	readonly downNodesCount: number;
	readonly hasRemoteNodes: boolean;
	readonly totalNodesCount: number;
	readonly localProfilesCount: number;
	readonly upsOnBattery: boolean;
	readonly dirtyCount: number;
	readonly stagedCount: number;
	readonly restartRequired: boolean;
}

function isRouteActive(href: string, exact: boolean, pathname: string): boolean {
	const normPath =
		pathname.endsWith('/') && pathname.length > 1 ? pathname.slice(0, -1) : pathname;
	const normHref = href.endsWith('/') && href.length > 1 ? href.slice(0, -1) : href;
	if (exact) {
		return normPath === normHref || normPath === '';
	}
	return normPath === normHref || normPath.startsWith(`${normHref}/`);
}

export function badgeToneClasses(tone: NavBadgeTone): string {
	switch (tone) {
		case 'error':
			return 'border-error/45 bg-error/15 text-error';
		case 'warning':
			return 'border-warning/45 bg-warning/15 text-warning';
		case 'info':
			return 'border-info/40 bg-info/15 text-info';
		default:
			return 'border-base-300 bg-base-300/50 text-base-content/70';
	}
}

export function derivePrimaryNavItems(inp: PrimaryNavBadgeInputs): ActivePrimaryNavItem[] {
	const queuedCount = effectiveQueuedCount(inp.healthQueued, inp.liveUpcomingCount);
	const liveBadge =
		inp.liveActive > 0 ? inp.liveActive : queuedCount > 0 ? `${queuedCount}q` : null;

	const nodesBadge =
		inp.downNodesCount > 0
			? `${inp.downNodesCount} down`
			: inp.hasRemoteNodes
				? inp.totalNodesCount
				: null;

	const controlCount = inp.dirtyCount + inp.stagedCount;
	const controlBadge =
		controlCount > 0 ? controlCount : inp.restartRequired ? 'restart' : null;

	return PRIMARY_ROUTES.map((route): ActivePrimaryNavItem => {
		const href = inp.resolveHref(route.path);
		const active = isRouteActive(href, route.exact, inp.pathname);

		switch (route.key) {
			case 'live':
				return {
					key: route.key,
					label: route.label,
					shortLabel: route.shortLabel,
					href,
					active,
					badge: liveBadge,
					badgeTone: inp.liveActive > 0 ? 'info' : 'neutral'
				};
			case 'nodes':
				return {
					key: route.key,
					label: route.label,
					shortLabel: route.shortLabel,
					href,
					active,
					badge: nodesBadge,
					badgeTone: inp.downNodesCount > 0 ? 'error' : 'neutral'
				};
			case 'models':
				return {
					key: route.key,
					label: route.label,
					shortLabel: route.shortLabel,
					href,
					active,
					badge: inp.localProfilesCount > 0 ? inp.localProfilesCount : null,
					badgeTone: 'neutral'
				};
			case 'energy':
				return {
					key: route.key,
					label: route.label,
					shortLabel: route.shortLabel,
					href,
					active,
					badge: inp.upsOnBattery ? 'OB' : null,
					badgeTone: inp.upsOnBattery ? 'error' : 'neutral'
				};
			case 'control':
				return {
					key: route.key,
					label: route.label,
					shortLabel: route.shortLabel,
					href,
					active,
					badge: controlBadge,
					badgeTone: controlBadge ? 'warning' : 'neutral'
				};
			case 'api':
				return {
					key: route.key,
					label: route.label,
					shortLabel: route.shortLabel,
					href,
					active,
					badge: ALL_API_ENDPOINTS.length,
					badgeTone: 'neutral'
				};
			default:
				return {
					key: route.key,
					label: route.label,
					shortLabel: route.shortLabel,
					href,
					active,
					badge: null,
					badgeTone: 'neutral'
				};
		}
	});
}
