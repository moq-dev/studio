import { afterEach, beforeEach, expect, test } from "bun:test";
import { yieldNow } from "@moq/clock";
import { Effect, Signal } from "@moq/signals";
import { format, type Link } from "./link.ts";
import { forget, freshCanvas, read, remember, sessionErrors } from "./page.ts";

const KEY = "test-join";
const link: Link = { url: new URL("https://relay.example/room"), name: "alice", jwt: "token", generation: 2 };

let store: Map<string, string>;
let hash: string;
let banner: { textContent: string; hidden: boolean };

beforeEach(() => {
	store = new Map();
	hash = `#${format(link)}`;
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
		location: {
			get hash() {
				return hash;
			},
			pathname: "/join/",
			search: "",
		},
		history: {
			// Taking the fragment out of the address bar, as the browser does.
			replaceState: () => {
				hash = "";
			},
		},
	});
});

afterEach(() => {
	Object.assign(globalThis, {
		sessionStorage: undefined,
		location: undefined,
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
	expect(hash).toBe("");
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
