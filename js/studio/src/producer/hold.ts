/**
 * Whether the private preview has the stage, across gaps in its picture.
 *
 * @module
 */

import { Duration } from "@moq/clock";
import { type Effect, type Getter, Signal } from "@moq/signals";

/**
 * How long the picture may be gone before JPEGs cover for it. A switch takes
 * about 120 ms on a local software encoder, so only a broadcast without video gets here.
 */
export const GAP_LIMIT = Duration.millis(2000);

/**
 * `showing` with its short gaps filled in. Switching broadcasts drops the old
 * picture before the new one comes, and the mixer may end the old video before
 * the page hears why, neither of which is a reason to uncover an old JPEG.
 * Without `healthy` no picture is coming, so the gap ends at once.
 */
export function hold(effect: Effect, showing: Getter<boolean>, healthy: Getter<boolean>): Getter<boolean> {
	const ready = new Signal(false);
	effect.run((effect) => {
		if (!effect.get(healthy)) ready.set(false);
		else if (effect.get(showing)) ready.set(true);
		else if (ready.peek()) effect.timer(() => ready.set(false), GAP_LIMIT);
	});
	return ready;
}
