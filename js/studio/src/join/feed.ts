/**
 * The return feed: while a guest is in the room, the studio publishes the show
 * back to them, the program with everyone's sound but their own, at a path only
 * their own token may read.
 *
 * @module
 */

import * as Net from "@moq/net";
import type { Effect, Getter } from "@moq/signals";
import type * as Watch from "@moq/watch";

/**
 * Where the studio publishes `name`'s return feed in `generation`: `Room::feed_path` in
 * `rs/moq-studio/src/guests.rs`.
 */
export function path(name: string, generation: number): Net.Path.Valid {
	return Net.Path.from(`.return/${name}/${generation}`);
}

/** Why the return feed `show` plays is missing something, in words a participant can act on. */
export function feedError(effect: Effect, show: Watch.Player): string | undefined {
	const failures: [string, Getter<Error | undefined>][] = [["broadcast", show.broadcast.out.error]];
	// Without a canvas only the sound plays, and asking after the video would start its decoder.
	if (effect.get(show.in.video.canvas)) {
		failures.push(
			["video source", show.video.source.out.error],
			["video decoder", show.video.out.error],
			["video renderer", show.renderer.out.error],
		);
	}
	failures.push(["audio source", show.audio.source.out.error], ["audio decoder", show.audio.out.error]);
	for (const [source, failure] of failures) {
		const error = effect.get(failure);
		if (error) return `Return feed ${source} failed: ${error.message}. Leave and rejoin to try again.`;
	}
	return undefined;
}
