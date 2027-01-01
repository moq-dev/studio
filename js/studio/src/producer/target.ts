/**
 * Which mixer the page controls: from its own address, from the last visit, or
 * from the form.
 *
 * @module
 */

import type { Target } from "../api.ts";
import type { Store } from "../storage.ts";

/** What the address or the last visit said, perhaps not all of it. */
export interface Hint {
	url?: URL;
	token?: string;
}

function mixer(text: string): URL {
	const url = new URL(text);
	if (url.protocol !== "https:" && url.protocol !== "http:") {
		throw new Error(`A mixer’s address starts with https:// or http://, not ${url.protocol}//.`);
	}
	// Clear these in place: a path like //other.example resolved against the URL names another host.
	url.search = "";
	url.hash = "";
	return url;
}

/** The mixer's RFC 9110 tchar limit also makes the token a WebSocket subprotocol. */
function checked(token: string): string {
	if (typeof token !== "string" || !/^[!#$%&'*+.^_`|~0-9A-Za-z-]{1,256}$/.test(token)) {
		throw new Error("Use the mixer’s exact token (1–256 HTTP token characters, without spaces).");
	}
	return token;
}

/** Read what was typed into the form. */
export function entered(url: string, token: string): Target {
	if (!token) throw new Error("Type the token the mixer printed when it started.");
	let address: URL;
	try {
		address = mixer(url.trim());
	} catch (error) {
		throw error instanceof TypeError ? new Error("That is not an address.") : error;
	}
	return { url: address, token: checked(token) };
}

/**
 * Read the page's own address: `#mixer=<url>&token=<token>` from anywhere, or
 * the `#token=<token>` a mixer prints for the page it serves itself.
 */
export function addressed(page: URL): Hint {
	const fragment = new URLSearchParams(page.hash.slice(1));
	const address = fragment.get("mixer");
	const value = fragment.get("token");
	const token = value === null ? undefined : checked(value);
	if (address) return { url: mixer(address), token };
	return token ? { url: new URL("./", page), token } : {};
}

/** `page` without the token, for the address bar, history, and screen shares. */
export function stripped(page: URL): string {
	const url = new URL(page);
	url.searchParams.delete("token");
	url.hash = "";
	return url.href;
}

const STORED = "moq-studio-mixer";

/** Keep `target` until the tab closes, so a reload reconnects. */
export function remember(storage: Store, { url, token }: Target): void {
	storage.setItem(STORED, JSON.stringify({ url: url.href, token }));
}

export function forget(storage: Store): void {
	storage.removeItem(STORED);
}

/**
 * What `page` says, completed from the last visit. A token is only ever sent
 * to the mixer it was given for.
 */
export function resolve(page: URL, storage: Store): Hint {
	const hint = addressed(page);
	if (hint.token) return hint;
	const text = storage.getItem(STORED);
	if (!text) return hint;
	const { url, token } = JSON.parse(text) as { url: string; token: string };
	if (hint.url && hint.url.href !== url) return hint;
	return { url: new URL(url), token: checked(token) };
}
