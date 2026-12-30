// dashboard/svelte.config.js
import { readFileSync } from 'node:fs';
import adapter from '@sveltejs/adapter-static';
import { vitePreprocess } from '@sveltejs/vite-plugin-svelte';

const appVersion = readFileSync(new URL('../VERSION', import.meta.url), 'utf8').trim();

/** @type {import('@sveltejs/kit').Config} */
const config = {
	preprocess: vitePreprocess(),
	compilerOptions: {
		warningFilter: (warning) => !warning.filename?.includes('.svelte-kit/generated/')
	},
	kit: {
		adapter: adapter({
			pages: 'build',
			assets: 'build',
			fallback: '200.html',
			precompress: false,
			strict: false
		}),
		paths: {
			base: '/dashboard'
		},
		version: {
			name: appVersion
		}
	}
};

export default config;
