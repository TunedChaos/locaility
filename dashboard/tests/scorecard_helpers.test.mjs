// dashboard/tests/scorecard_helpers.test.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import {
	DEFAULT_TRUSTED_HF_ORGS,
	posteriorMeanPct,
	posteriorCredibleBandPct,
	priorSourceLabel,
	scorecardSourceBadge,
	escalationTone,
	filterScorecardRows,
	shortFingerprint,
	facetDomainGroup,
	facetLeaderSourceBadge,
	filterFacetLeaderRows,
	filterFacetScorecardRows
} from '../src/lib/utils/scorecard_helpers.ts';

test('DEFAULT_TRUSTED_HF_ORGS has all 23 orgs and key members', () => {
	assert.equal(DEFAULT_TRUSTED_HF_ORGS.length, 23);
	assert.equal(DEFAULT_TRUSTED_HF_ORGS.includes('Qwen'), true);
	assert.equal(DEFAULT_TRUSTED_HF_ORGS.includes('meta-llama'), true);
	assert.equal(DEFAULT_TRUSTED_HF_ORGS.includes('second-state'), true);
	assert.equal(DEFAULT_TRUSTED_HF_ORGS.includes('lmstudio-community'), true);
	// No duplicates.
	assert.equal(new Set(DEFAULT_TRUSTED_HF_ORGS).size, 23);
});

test('posteriorMeanPct computes rounded percentage', () => {
	assert.equal(posteriorMeanPct(3, 3), 50);
	assert.equal(posteriorMeanPct(9, 1), 90);
	assert.equal(posteriorMeanPct(1, 9), 10);
	assert.equal(posteriorMeanPct(2.5, 2.5), 50);
	assert.equal(posteriorMeanPct(7, 3), 70);
});

test('posteriorMeanPct guards NaN, zero, and negative sums with fallback 50', () => {
	assert.equal(posteriorMeanPct(Number.NaN, 1), 50);
	assert.equal(posteriorMeanPct(1, Number.NaN), 50);
	assert.equal(posteriorMeanPct(0, 0), 50);
	assert.equal(posteriorMeanPct(-1, -1), 50);
	assert.equal(posteriorMeanPct(-5, 5), 50);
	assert.equal(posteriorMeanPct(Number.POSITIVE_INFINITY, 1), 50);
});

test('posteriorMeanPct rounds to one decimal', () => {
	// 2/3 = 66.666... -> 66.7
	assert.equal(posteriorMeanPct(2, 1), 66.7);
	// 1/3 = 33.333... -> 33.3
	assert.equal(posteriorMeanPct(1, 2), 33.3);
});

test('posteriorCredibleBandPct computes mean, band, and std', () => {
	const band = posteriorCredibleBandPct(3, 3);
	assert.equal(band.meanPct, 50);
	assert.equal(band.stdPct, 18.9);
	assert.equal(band.lowPct, 31.1);
	assert.equal(band.highPct, 68.9);
	assert.ok(band.lowPct <= band.meanPct);
	assert.ok(band.meanPct <= band.highPct);
});

test('posteriorCredibleBandPct clamps band to [0, 100]', () => {
	// Very strong prior: mean near 100, high clamped to 100.
	const band = posteriorCredibleBandPct(99, 1);
	assert.equal(band.meanPct, 99);
	assert.equal(band.highPct, 100);
	assert.ok(band.lowPct >= 0);
	// Very weak: mean near 0, low clamped to 0.
	const weak = posteriorCredibleBandPct(1, 99);
	assert.equal(weak.meanPct, 1);
	assert.equal(weak.lowPct, 0);
});

test('posteriorCredibleBandPct guards invalid inputs', () => {
	assert.deepEqual(posteriorCredibleBandPct(Number.NaN, 1), {
		meanPct: 50,
		lowPct: 50,
		highPct: 50,
		stdPct: 0
	});
	assert.deepEqual(posteriorCredibleBandPct(0, 0), {
		meanPct: 50,
		lowPct: 50,
		highPct: 50,
		stdPct: 0
	});
	assert.deepEqual(posteriorCredibleBandPct(-2, -2), {
		meanPct: 50,
		lowPct: 50,
		highPct: 50,
		stdPct: 0
	});
});

test('scorecardSourceBadge follows empirical/seeded/warming/weak-prior precedence', () => {
	assert.deepEqual(scorecardSourceBadge({ total_runs: 5, is_seeded: false, prior_source: 'none' }), {
		label: 'empirical',
		tone: 'success'
	});
	// total_runs >= 5 wins even when seeded.
	assert.deepEqual(scorecardSourceBadge({ total_runs: 10, is_seeded: true, prior_source: 'x' }), {
		label: 'empirical',
		tone: 'success'
	});
	assert.deepEqual(scorecardSourceBadge({ total_runs: 3, is_seeded: true, prior_source: 'x' }), {
		label: 'calibrated',
		tone: 'info'
	});
	assert.deepEqual(scorecardSourceBadge({ total_runs: 3, is_seeded: false, prior_source: 'x' }), {
		label: 'warming',
		tone: 'info'
	});
	assert.deepEqual(scorecardSourceBadge({ total_runs: 0, is_seeded: false, prior_source: 'x' }), {
		label: 'weak prior',
		tone: 'warning'
	});
	// Seeded with zero runs is still calibrated.
	assert.deepEqual(scorecardSourceBadge({ total_runs: 0, is_seeded: true, prior_source: 'x' }), {
		label: 'calibrated',
		tone: 'info'
	});
	// Community leaderboard priors get distinct info badges when total_runs === 0 && !is_seeded.
	assert.deepEqual(
		scorecardSourceBadge({
			total_runs: 0,
			is_seeded: false,
			prior_source: 'community_leaderboard_matched'
		}),
		{ label: 'community (hw)', tone: 'info' }
	);
	assert.deepEqual(
		scorecardSourceBadge({
			total_runs: 0,
			is_seeded: false,
			prior_source: 'community_leaderboard_cross_bracket'
		}),
		{ label: 'community', tone: 'info' }
	);
	assert.equal(
		priorSourceLabel('community_leaderboard_matched'),
		'community benchmark (matched GPU bracket)'
	);
	assert.equal(priorSourceLabel(''), 'neutral prior');
});

test('escalationTone maps rates to tones with neutral for no runs', () => {
	assert.equal(escalationTone(0, 0), 'neutral');
	assert.equal(escalationTone(5, 0), 'neutral');
	assert.equal(escalationTone(4, 10), 'error');
	assert.equal(escalationTone(3, 10), 'warning');
	assert.equal(escalationTone(1, 10), 'success');
	assert.equal(escalationTone(0, 10), 'success');
	// Boundary: exactly 0.35 is not > 0.35, falls to warning.
	assert.equal(escalationTone(3.5, 10), 'warning');
	// Boundary: exactly 0.10 is not > 0.10, falls to success.
	assert.equal(escalationTone(1, 10), 'success');
	assert.equal(escalationTone(Number.NaN, 10), 'neutral');
});

test('filterScorecardRows filters by node, tier, both, and none', () => {
	const rows = [
		{ node_id: 'local', task_tier: 'large', model_id: 'a' },
		{ node_id: 'local', task_tier: 'small', model_id: 'b' },
		{ node_id: 'remote', task_tier: 'large', model_id: 'c' },
		{ node_id: 'remote', task_tier: 'medium', model_id: 'd' }
	];
	assert.deepEqual(
		filterScorecardRows(rows, 'local', '').map((r) => r.model_id),
		['a', 'b']
	);
	assert.deepEqual(
		filterScorecardRows(rows, '', 'large').map((r) => r.model_id),
		['a', 'c']
	);
	assert.deepEqual(
		filterScorecardRows(rows, 'remote', 'large').map((r) => r.model_id),
		['c']
	);
	assert.deepEqual(
		filterScorecardRows(rows, '', '').map((r) => r.model_id),
		['a', 'b', 'c', 'd']
	);
	assert.deepEqual(
		filterScorecardRows(rows, 'all', 'all').map((r) => r.model_id),
		['a', 'b', 'c', 'd']
	);
	assert.deepEqual(filterScorecardRows(rows, 'missing', ''), []);
});

test('shortFingerprint truncates fp_ hashes and handles empty inputs', () => {
	assert.equal(shortFingerprint('fp_ea280a3be3225214'), 'fp_ea280a3b');
	assert.equal(shortFingerprint(''), '');
	assert.equal(shortFingerprint(null), '');
	assert.equal(shortFingerprint(undefined), '');
	assert.equal(shortFingerprint('   '), '');
	// Short fp_ strings are preserved.
	assert.equal(shortFingerprint('fp_short'), 'fp_short');
	// Non-fp_ strings fall back to first 8 chars.
	assert.equal(shortFingerprint('abcdefghijkl'), 'abcdefgh');
});

test('facetDomainGroup, facetLeaderSourceBadge, and filterFacetLeaderRows classify and filter specialty facets', () => {
	assert.equal(facetDomainGroup('code/systems/rust'), 'code');
	assert.equal(facetDomainGroup('safety/moderation/guardrail'), 'code');
	assert.equal(facetDomainGroup('spatial-3d/scene/openusd'), 'spatial-3d');
	assert.equal(facetDomainGroup('business/accounting/reconciliation'), 'business');
	assert.equal(facetDomainGroup('research/medical/clinical'), 'science-data');
	assert.equal(facetDomainGroup('vision/document/ocr-vqa'), 'vision-2d');
	assert.equal(facetDomainGroup('music/waveform/generation'), 'media');
	assert.equal(facetDomainGroup('control/gui/desktop'), 'control');
	assert.equal(facetDomainGroup('engineering/cad/parametric'), 'engineering');
	assert.equal(facetDomainGroup('engineering/eda/pcb'), 'engineering');
	assert.equal(facetDomainGroup('code/game/unity'), 'game');
	assert.equal(facetDomainGroup('code/security/reverse-engineering'), 'security');
	assert.equal(facetDomainGroup('office/document/ooxml'), 'office');
	assert.equal(facetDomainGroup('spatial-3d/dcc/maya'), 'spatial-3d');

	assert.deepEqual(facetLeaderSourceBadge('empirical'), { label: 'empirical', tone: 'success' });
	assert.deepEqual(facetLeaderSourceBadge('configured_affinity'), {
		label: 'model card / spec',
		tone: 'neutral'
	});

	const sample = [
		{ facet: 'code/systems/rust', total_runs: 12 },
		{ facet: 'spatial-3d/scene/openusd', total_runs: 0 },
		{ facet: 'business/accounting/reconciliation', total_runs: 6 }
	];
	assert.deepEqual(
		filterFacetLeaderRows(sample, 'spatial-3d', 'all').map((r) => r.facet),
		['spatial-3d/scene/openusd']
	);
	assert.deepEqual(
		filterFacetLeaderRows(sample, 'all', 'empirical').map((r) => r.facet),
		['code/systems/rust', 'business/accounting/reconciliation']
	);
	assert.deepEqual(
		filterFacetLeaderRows(sample, 'all', 'configured').map((r) => r.facet),
		['spatial-3d/scene/openusd']
	);
});

test('filterFacetScorecardRows filters by node, domain, and collapses ancestor roll-ups in leafOnly mode', () => {
	const rows = [
		{
			node_id: 'local',
			model_id: 'piper-lessac',
			facet: 'audio',
			execution_mode: 'cpu',
			runtime: 'piper',
			total_runs: 10
		},
		{
			node_id: 'local',
			model_id: 'piper-lessac',
			facet: 'audio/speech',
			execution_mode: 'cpu',
			runtime: 'piper',
			total_runs: 10
		},
		{
			node_id: 'local',
			model_id: 'piper-lessac',
			facet: 'audio/speech/tts',
			execution_mode: 'cpu',
			runtime: 'piper',
			total_runs: 10
		},
		{
			node_id: 'worker-3900x',
			model_id: 'whisper-turbo',
			facet: 'audio/speech/stt',
			execution_mode: 'cpu',
			runtime: 'whispercpp',
			total_runs: 4
		},
		{
			node_id: 'worker-3900x',
			model_id: 'sd15-q4',
			facet: 'art-2d/raster/illustration',
			execution_mode: 'gpu',
			runtime: 'sdcpp',
			total_runs: 4
		}
	];

	assert.deepEqual(
		filterFacetScorecardRows(rows, 'all', 'all', true).map((r) => `${r.node_id}:${r.facet}`),
		[
			'local:audio/speech/tts',
			'worker-3900x:audio/speech/stt',
			'worker-3900x:art-2d/raster/illustration'
		]
	);
	assert.deepEqual(
		filterFacetScorecardRows(rows, 'media', 'worker-3900x', true).map((r) => r.facet),
		['audio/speech/stt']
	);
	assert.equal(filterFacetScorecardRows(rows, 'media', 'local', false).length, 3);
});