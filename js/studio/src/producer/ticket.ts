/**
 * Which ticket each dial of the private preview presents. One is good for a
 * single connection, and only shortly after the mixer made it.
 *
 * @module
 */

import { Duration, sleep } from "@moq/clock";
import type * as Net from "@moq/net";
import type { Private } from "./preview.ts";

/** Answer the first of `dials` with the ticket already in hand, and each later one with a fresh ticket. */
export async function present(
	dials: Pick<Net.Connection.Dials, "next">,
	first: string,
	refresh: () => Promise<Pick<Private, "token">>,
): Promise<void> {
	let ticket: string | undefined = first;
	for (;;) {
		const dial = await dials.next();
		if (!dial) return;
		let delay = 200;
		while (!dial.signal.aborted) {
			try {
				const token = ticket ?? (await refresh()).token;
				ticket = undefined;
				dial.present([token]);
				break;
			} catch (_error) {
				if (dial.signal.aborted) break;
				await sleep(Duration.millis(delay), { signal: dial.signal }).catch(() => undefined);
				delay = Math.min(delay * 2, 5000);
			}
		}
	}
}
