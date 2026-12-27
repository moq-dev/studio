/**
 * Find join page elements, show failures, and read the guest's link from
 * the address bar.
 *
 * @module
 */

import type { Effect, Getter } from "@moq/signals";
import { format, type Link, parse } from "./link.ts";

/** The element with `id`, which the page's HTML always has. */
export function element<T extends HTMLElement>(id: string): T {
	const found = document.getElementById(id);
	if (!found) throw new Error(`missing #${id}`);
	return found as T;
}

/** Show a link or device error in the page's banner. */
export function fail(err: unknown): void {
	const error = element("error");
	error.textContent = err instanceof Error ? err.message : String(err);
	error.hidden = false;
}

type Failure = Getter<Error | undefined>;

/** Keep the banner in sync with the joined session, clearing it on recovery or Leave. */
export function sessionErrors(
	session: Effect,
	connection: Failure,
	renewal: Failure,
	playback: [string, Failure][],
): void {
	const banner = element("error");
	session.run((effect) => {
		const disconnected = effect.get(connection);
		if (disconnected) {
			fail(`Connection failed: ${disconnected.message}`);
			return;
		}
		const messages = [];
		const renewalError = effect.get(renewal);
		if (renewalError) messages.push(`Token renewal failed: ${renewalError.message}.`);
		for (const [source, failure] of playback) {
			const error = effect.get(failure);
			if (error) {
				messages.push(`Return feed ${source} failed: ${error.message}. Leave and rejoin to try again.`);
				break;
			}
		}
		banner.textContent = messages.join(" ");
		banner.hidden = messages.length === 0;
	});
	session.cleanup(() => {
		banner.hidden = true;
		banner.textContent = "";
	});
}

/**
 * `use` on the page's session storage, or `undefined` where the browser denies
 * it, which only costs rejoining after a reload.
 */
export function stored<T>(use: (storage: Storage) => T): T | undefined {
	try {
		return use(sessionStorage);
	} catch {
		return undefined;
	}
}

/** Keep `link` under `key` in session storage, so a reload while joined rejoins. */
export function remember(key: string, link: Link): void {
	stored((storage) => storage.setItem(key, format(link)));
}

/** Drop the link under `key`, so a reload after leaving asks for the host's link again. */
export function forget(key: string): void {
	stored((storage) => storage.removeItem(key));
}

/**
 * The link this page was opened with, moved out of the address bar and kept
 * under `key` in session storage, so a reload rejoins.
 */
export function read(key: string): Link {
	const fragment = location.hash.slice(1) || stored((storage) => storage.getItem(key));
	if (!fragment) throw new Error("open the link the host sent you");
	const link = parse(fragment);
	// Out of the address bar, history, and anything that shows them, such as a screen share.
	stored((storage) => storage.setItem(key, fragment));
	history.replaceState(null, "", location.pathname + location.search);
	return link;
}
