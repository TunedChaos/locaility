// dashboard/vite.config.ts
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import adapter from '@sveltejs/adapter-static';
import { sveltekit } from '@sveltejs/kit/vite';
import { vitePreprocess } from '@sveltejs/vite-plugin-svelte';
import tailwindcss from '@tailwindcss/vite';
import { defineConfig } from 'vite';

const appVersion = readFileSync(new URL('../VERSION', import.meta.url), 'utf8').trim();

export default defineConfig({
	resolve: {
		alias: {
			$lib: fileURLToPath(new URL('./src/lib', import.meta.url))
		}
	},
	plugins: [
		tailwindcss(),
		sveltekit({
			preprocess: vitePreprocess(),
			compilerOptions: {
				warningFilter: (warning) => !warning.filename?.includes('.svelte-kit/generated/')
			},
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
		})
	],
	server: {
		proxy: {
			'/health': 'http://127.0.0.1:18765',
			'/v1': 'http://127.0.0.1:18765',
			'/admin': 'http://127.0.0.1:18765',
			'/events': 'http://127.0.0.1:18765',
			'/dashboard/ws': {
				target: 'ws://127.0.0.1:18765',
				ws: true
			}
		}
	}
});
