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
	/** Report that the followed broadcast ended or the effect was closed. */
	onClose?: () => void;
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
	const onClose = options.onClose ?? (() => {});
	const signals = new Effect();
	signals.run((effect) => {
		const reader = effect.get(origin);
		if (!reader) return;
		const request = reader.follow(renewals);
		effect.cleanup(() => request.close());

		effect.run((effect) => {
			const broadcast = effect.get(request.active);
			if (!broadcast) return;
			const active = () => !effect.abort.aborted && request.active.peek() === broadcast;
			let track: Net.Track.Subscriber | undefined;
			effect.cleanup(() => track?.close());
			effect.cleanup(() => {
				try {
					onClose();
				} catch (error) {
					console.error("guest token renewal close reporter failed", error);
				}
			});
			effect.spawn(async () => {
				let delay = RETRY_INITIAL;
				while (active()) {
					let frame: Net.Group.Frame | undefined;
					try {
						track ??= broadcast.track(TRACK).subscribe();
						// The effect cleanup closes the track and releases a pending read.
						const group = await track.recvGroup();
						if (!group) return;
						try {
							if (!active()) return;
							frame = await effect.race([group.readFrame()]);
						} catch (error) {
							// A newer token superseded this one. Stay on the same track.
							if (error instanceof Net.Errors.Stream && error.code === Net.StreamCode.Old) continue;
							throw error;
						} finally {
							group.close();
						}
					} catch (error) {
						if (!active()) return;
						track?.close();
						track = undefined;
						try {
							onError(error);
						} catch (reportError) {
							console.error("guest token renewal error reporter failed", reportError);
						}
						await effect.race([
							new Promise<void>((resolve) => effect.timer(resolve, Duration.millis(delay))),
						]);
						delay = Math.min(delay * 2, RETRY_MAX);
						continue;
					}
					if (!active()) return;
					const token = frame && new TextDecoder().decode(frame.payload);
					if (token) {
						delay = RETRY_INITIAL;
						renewed(token);
					}
				}
			});
		});
	});
	return signals;
}
