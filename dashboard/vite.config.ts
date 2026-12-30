// dashboard/vite.config.ts
import tailwindcss from '@tailwindcss/vite';
import { sveltekit } from '@sveltejs/kit/vite';
import { defineConfig } from 'vite';

export default defineConfig({
	plugins: [tailwindcss(), sveltekit()],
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
