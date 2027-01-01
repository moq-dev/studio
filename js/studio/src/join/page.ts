/**
 * Find join page elements, show failures, and read the guest's link from
 * the address bar.
 *
 * @module
 */

import type { Effect, Getter } from "@moq/signals";
import { session as storage } from "../storage.ts";
import { format, type Link, parse } from "./link.ts";

/** The element with `id`, which the page's HTML always has. */
export function element<T extends HTMLElement>(id: string): T {
	const found = document.getElementById(id);
	if (!found) throw new Error(`missing #${id}`);
	return found as T;
}

/** The canvas with `id`, made anew, since each session's renderer keeps the one it drew on. */
export function freshCanvas(id: string): HTMLCanvasElement {
	const old = element<HTMLCanvasElement>(id);
	const canvas = old.cloneNode() as HTMLCanvasElement;
	old.replaceWith(canvas);
	return canvas;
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
	feed: (effect: Effect) => string | undefined,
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
		const feedError = feed(effect);
		if (feedError) messages.push(feedError);
		banner.textContent = messages.join(" ");
		banner.hidden = messages.length === 0;
	});
	session.cleanup(() => {
		banner.hidden = true;
		banner.textContent = "";
	});
}

/** Keep `link` under `key` in session storage, so a reload while joined rejoins. */
export function remember(key: string, link: Link): void {
	storage.setItem(key, format(link));
}

/** Drop the link under `key`, so a reload after leaving asks for the host's link again. */
export function forget(key: string): void {
	storage.removeItem(key);
}

/**
 * The link this page was opened with, moved out of the address bar and kept
 * under `key` in session storage, so a reload rejoins.
 */
export function read(key: string): Link {
	const fragment = location.hash.slice(1) || storage.getItem(key);
	if (!fragment) throw new Error("open the link the host sent you");
	const link = parse(fragment);
	// Out of the address bar, history, and anything that shows them, such as a screen share.
	storage.setItem(key, fragment);
	// A whole URL, since a bare path like //join/ names another host, which the browser refuses.
	const page = new URL(location.href);
	page.hash = "";
	history.replaceState(null, "", page.href);
	return link;
}
