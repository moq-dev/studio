import { afterEach, beforeEach, expect, test } from "bun:test";
import { yieldNow } from "@moq/clock";
import { Effect, Signal } from "@moq/signals";
import { format, type Link } from "./link.ts";
import { forget, freshCanvas, read, remember, sessionErrors } from "./page.ts";

const KEY = "test-join";
const link: Link = { url: new URL("https://relay.example/room"), name: "alice", jwt: "token", generation: 2 };

let store: Map<string, string>;
let page: URL;
let banner: { textContent: string; hidden: boolean };

beforeEach(() => {
	store = new Map();
	page = new URL(`https://studio.example/join/?debug=1#${format(link)}`);
	const storage = {
		getItem: (key: string) => store.get(key) ?? null,
		setItem: (key: string, value: string) => void store.set(key, value),
		removeItem: (key: string) => void store.delete(key),
	};
	banner = { textContent: "", hidden: true };
	Object.assign(globalThis, {
		document: {
			getElementById: (id: string) => (id === "error" ? banner : undefined),
		},
		sessionStorage: storage,
		history: {
			// The browser resolves the address against the page and refuses another origin.
			replaceState: (_state: unknown, _title: string, address: string) => {
				const next = new URL(address, page);
				if (next.origin !== page.origin) throw new DOMException("another origin", "SecurityError");
				page = next;
			},
		},
	});
	Object.defineProperty(globalThis, "location", { configurable: true, get: () => page });
});

afterEach(() => {
	Object.defineProperty(globalThis, "location", { configurable: true, writable: true, value: undefined });
	Object.assign(globalThis, {
		sessionStorage: undefined,
		history: undefined,
		document: undefined,
	});
});

test("renewal and return feed errors clear independently and disappear on Leave", async () => {
	const session = new Effect();
	const connection = new Signal<Error | undefined>(undefined);
	const renewal = new Signal<Error | undefined>(new Error("stream reset"));
	const broadcast = new Signal<Error | undefined>(new Error("refused"));
	sessionErrors(session, connection, renewal, (effect) => {
		const error = effect.get(broadcast);
		return error && `Return feed broadcast failed: ${error.message}`;
	});
	await yieldNow();
	expect(banner.hidden).toBe(false);
	expect(banner.textContent).toContain("Token renewal failed: stream reset");
	expect(banner.textContent).toContain("Return feed broadcast failed: refused");

	connection.set(new Error("relay unavailable"));
	await yieldNow();
	expect(banner).toEqual({ textContent: "Connection failed: relay unavailable", hidden: false });
	connection.set(undefined);
	renewal.set(undefined);
	await yieldNow();
	expect(banner.textContent).not.toContain("stream reset");
	expect(banner.textContent).toContain("refused");
	broadcast.set(undefined);
	await yieldNow();
	expect(banner.hidden).toBe(true);

	renewal.set(new Error("offline"));
	await yieldNow();
	expect(banner.hidden).toBe(false);
	session.close();
	expect(banner).toEqual({ textContent: "", hidden: true });
});

test("a reload after Join, Leave, and Join again rejoins with the same link", () => {
	// First load from the host's link, then Join.
	expect(read(KEY)).toEqual(link);
	remember(KEY, link);
	// Leave, then Join again.
	forget(KEY);
	remember(KEY, link);

	// The reload has no fragment, only what session storage kept.
	expect(page.href).toBe("https://studio.example/join/?debug=1");
	expect(read(KEY)).toEqual(link);
});

test("a page served under two slashes still takes the link out of the address bar", () => {
	page = new URL(`https://studio.example//join/#${format(link)}`);
	expect(read(KEY)).toEqual(link);
	expect(page.href).toBe("https://studio.example//join/");
	expect(read(KEY)).toEqual(link);
});

test("a reload while left needs the host's link again", () => {
	read(KEY);
	remember(KEY, link);
	forget(KEY);

	expect(() => read(KEY)).toThrow("open the link the host sent you");
});

test("a renewed token is what a reload rejoins with", () => {
	read(KEY);
	remember(KEY, { ...link, jwt: "renewed" });

	expect(read(KEY).jwt).toBe("renewed");
});

test("each session draws on a canvas of its own", () => {
	const made = (): object => ({ cloneNode: made, replaceWith: (next: object) => (shown = next) });
	let shown = made();
	Object.assign(globalThis, { document: { getElementById: () => shown } });
	const first = shown;
	const second = freshCanvas("preview");
	expect(second as object).toBe(shown);
	expect(shown).not.toBe(first);
	expect(freshCanvas("preview")).not.toBe(second);
});
