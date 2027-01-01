/**
 * Plays the mixer's private preview over MoQ.
 *
 * @module
 */

import { Duration, sleep } from "@moq/clock";
import * as Net from "@moq/net";
import { Effect, type Getter, Signal } from "@moq/signals";
import * as Watch from "@moq/watch";
import { VERSION } from "../join/renew.ts";
import { hold } from "./hold.ts";
import type { Playback, Private } from "./preview.ts";
import { present } from "./ticket.ts";

/** Play the private preview into `canvas` with @moq/watch, using its read-only token alone. */
export function watch(
	canvas: HTMLCanvasElement,
	muted: Getter<boolean>,
	mixerUrl: URL,
): (descriptor: Private, refresh: () => Promise<Private>) => Playback {
	return ({ url, program, token }, refresh) => {
		const signals = new Effect();
		const name = new Signal(Net.Path.from(program));
		const dials = new Net.Connection.Dials();
		const base = new URL(mixerUrl);
		if (!base.pathname.endsWith("/")) base.pathname += "/";
		const connection = new Net.Connection({
			url: new URL(url.startsWith("/") ? `.${url}` : url, base),
			versions: [VERSION],
			tokens: dials,
			webtransport: { enabled: false },
			enabled: true,
		});
		signals.spawn(() => present(dials, token, refresh));
		let retryDelay = 200;
		signals.run((effect) => {
			if (effect.get(connection.status) !== "disconnected" || effect.get(connection.error) === undefined) return;
			effect.spawn(async () => {
				const delay = retryDelay;
				await sleep(Duration.millis(delay), { signal: effect.abort }).catch(() => undefined);
				if (effect.abort.aborted) return;
				connection.retry();
				retryDelay = Math.min(delay * 2, 5000);
			});
		});
		signals.run((effect) => {
			if (effect.get(connection.status) === "connected") retryDelay = 200;
		});
		signals.cleanup(() => connection.close());
		const player = new Watch.Player({
			origin: connection.origin,
			name,
			viewer: { viewers: connection.viewers },
			// The JPEGs cover the canvas until it paints.
			video: { canvas, visible: "always" },
			audio: { muted },
		});
		signals.cleanup(() => player.close());
		const showing = new Signal(false);
		const healthy = new Signal(false);
		signals.run((effect) => {
			const painted = effect.get(player.renderer.painted) !== undefined;
			const status = effect.get(player.broadcast.out.status);
			showing.set(painted && status === "live");
			const connected = effect.get(connection.status) === "connected";
			const failed = effect.get(player.video.out.error) ?? effect.get(player.renderer.out.error);
			healthy.set(connected && !failed && status !== "error" && status !== "unsupported");
		});
		const ready = hold(signals, showing, healthy);
		return { ready, switch: (broadcast) => name.set(Net.Path.from(broadcast)), close: () => signals.close() };
	};
}
