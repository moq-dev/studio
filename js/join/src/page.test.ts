import { afterEach, beforeEach, expect, test } from "bun:test";
import { format, type Link } from "./link.ts";
import { forget, read, remember } from "./page.ts";

const KEY = "test-join";
const link: Link = { url: new URL("https://relay.example/room"), name: "alice", jwt: "token", generation: 2 };

let store: Map<string, string>;
let hash: string;

beforeEach(() => {
	store = new Map();
	hash = `#${format(link)}`;
	const storage = {
		getItem: (key: string) => store.get(key) ?? null,
		setItem: (key: string, value: string) => void store.set(key, value),
		removeItem: (key: string) => void store.delete(key),
	};
	Object.assign(globalThis, {
		sessionStorage: storage,
		location: {
			get hash() {
				return hash;
			},
			pathname: "/",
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
	Object.assign(globalThis, { sessionStorage: undefined, location: undefined, history: undefined });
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
