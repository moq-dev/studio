/**
 * Plays the mixer's private preview over MoQ.
 *
 * @module
 */

import * as Net from "@moq/net";
import { Effect, type Getter, Signal } from "@moq/signals";
import * as Watch from "@moq/watch";
import { VERSION } from "../join/renew.ts";
import type { Playback, Private } from "./preview.ts";

/** Play the private preview into `canvas` with @moq/watch, using its read-only token alone. */
export function watch(canvas: HTMLCanvasElement, muted: Getter<boolean>): (descriptor: Private) => Playback {
	return ({ url, broadcast, token }) => {
		const signals = new Effect();
		const connection = new Net.Connection({
			url: new URL(url),
			versions: [VERSION],
			tokens: [token],
			enabled: true,
		});
		signals.cleanup(() => connection.close());
		const player = new Watch.Player({
			origin: connection.origin,
			name: Net.Path.from(broadcast ?? ""),
			viewer: { viewers: connection.viewers },
			// The JPEGs cover the canvas until it paints.
			video: { canvas, visible: "always" },
			audio: { muted },
		});
		signals.cleanup(() => player.close());
		const ready = new Signal(false);
		signals.run((effect) => {
			const painted = effect.get(player.renderer.painted) !== undefined;
			const live = effect.get(player.broadcast.out.status) === "live";
			const connected = effect.get(connection.status) === "connected";
			const failed = effect.get(player.video.out.error) ?? effect.get(player.renderer.out.error);
			ready.set(painted && live && connected && !failed);
		});
		return { ready, close: () => signals.close() };
	};
}
