import { resolve } from "node:path";
import { defineConfig } from "vite";
import { libav } from "../../moq/js/common/vite-plugin-libav.ts";
import { worklet } from "../../moq/js/common/vite-plugin-worklet.ts";

export default defineConfig({
	// Relative asset URLs, so the built page works from any path it is hosted under.
	base: "./",
	// The moq packages are sources, whose audio worklets and video worker this bundles.
	plugins: [worklet(), libav()],
	build: {
		target: "esnext",
		// @moq/publish's capture and encode pipeline is most of the page, in one chunk.
		chunkSizeWarningLimit: 1200,
		rolldownOptions: {
			input: {
				producer: resolve(import.meta.dirname, "index.html"),
				join: resolve(import.meta.dirname, "join/index.html"),
			},
		},
	},
	optimizeDeps: {
		// A prebuilt wasm module, which the dev server's dependency scan cannot bundle.
		exclude: ["@moq/libav"],
	},
});
