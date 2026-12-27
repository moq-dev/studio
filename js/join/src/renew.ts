/**
 * Renewal: while a guest is in the room, the studio publishes a fresh token for
 * them every half link lifetime, at a path only their own token may read. The
 * page presents each one on its live session, so the guest stays past the
 * link's expiry without reconnecting.
 *
 * @module
 */

import { Duration } from "@moq/clock";
import * as Net from "@moq/net";
import { Effect, type Getter } from "@moq/signals";

/** The version that presents a token on a live session, and the only one the page offers. */
export const VERSION = "moq-lite-07";

/**
 * Where the studio publishes `name`'s tokens in `generation`: `Room::renewal_path` in
 * `rs/moq-studio/src/guests.rs`.
 */
export function path(name: string, generation: number): Net.Path.Valid {
	return Net.Path.from(`.renew/${name}/${generation}`);
}

/** The track of those tokens, one group each: `TOKEN_TRACK` in `rs/moq-studio/src/guests.rs`. */
const TRACK = "token";

// Match @moq/net's default reconnect pacing, keeping retry pressure bounded while a renewal stream
// is broken. The room renews at half of the guest expiry, which is at least one minute.
const RETRY_INITIAL = 200;
const RETRY_MAX = 5000;

export interface FollowOptions {
	/** Report a stream error before following it again. */
	onError?: (error: unknown) => void;
}

/**
 * Hand `renewed` each token the studio publishes at `renewals` in `origin`, across
 * the studio's restarts, until the returned effect is closed.
 */
export function follow(
	origin: Getter<Net.Origin.Reader | undefined>,
	renewals: Net.Path.Valid,
	renewed: (token: string) => void,
	options: FollowOptions = {},
): Effect {
	const onError = options.onError ?? ((error: unknown) => console.warn("guest token renewal stream reset", error));
	const signals = new Effect();
	signals.run((effect) => {
		const reader = effect.get(origin);
		if (!reader) return;
		const request = reader.follow(renewals);
		effect.cleanup(() => request.close());

		effect.run((effect) => {
			const broadcast = effect.get(request.active);
			if (!broadcast) return;
			let track = broadcast.track(TRACK).subscribe();
			effect.cleanup(() => track.close());
			effect.spawn(async () => {
				let delay = RETRY_INITIAL;
				const recover = async (error: unknown): Promise<boolean> => {
					if (effect.abort.aborted) return false;
					try {
						onError(error);
					} catch (reportError) {
						console.error("guest token renewal error reporter failed", reportError);
					}
					const retry = await effect.race([
						new Promise<true>((resolve) => effect.timer(() => resolve(true), Duration.millis(delay))),
					]);
					if (!retry || effect.abort.aborted) return false;
					if (request.active.peek() !== broadcast) return false;
					track.close();
					try {
						track = broadcast.track(TRACK).subscribe();
					} catch (resubscribeError) {
						if (!effect.abort.aborted) {
							try {
								onError(resubscribeError);
							} catch (reportError) {
								console.error("guest token renewal error reporter failed", reportError);
							}
						}
						return false;
					}
					delay = Math.min(delay * 2, RETRY_MAX);
					return true;
				};
				for (;;) {
					let group: Net.Group.Consumer | undefined;
					try {
						group = await effect.race([track.recvGroup()]);
						if (effect.abort.aborted) return;
					} catch (err) {
						if (!(await recover(err))) return;
						continue;
					}
					if (!group) return;
					let frame: Net.Group.Frame | undefined;
					try {
						frame = await effect.race([group.readFrame()]);
						if (effect.abort.aborted) return;
					} catch (err) {
						// A group a newer token superseded before it completed: read that one.
						if (err instanceof Net.Errors.Stream && err.code === Net.StreamCode.Old) continue;
						if (!(await recover(err))) return;
						continue;
					}
					const token = frame && new TextDecoder().decode(frame.payload);
					if (token) renewed(token);
					delay = RETRY_INITIAL;
				}
			});
		});
	});
	return signals;
}
