import { beforeEach, expect, test } from "bun:test";
import * as fc from "fast-check";
import { addressed, entered, forget, remember, resolve, stripped } from "./target.ts";

let kept: Map<string, string>;
let storage: Storage;
beforeEach(() => {
	kept = new Map();
	storage = {
		getItem: (key: string) => kept.get(key) ?? null,
		setItem: (key: string, value: string) => void kept.set(key, value),
		removeItem: (key: string) => void kept.delete(key),
	} as Storage;
});

test("the address names a mixer anywhere, or the one serving the page", () => {
	const far = addressed(
		new URL("https://studio.example/#mixer=https%3A%2F%2Fbox.example%3A8080%2Fa%3Fb&token=t%2B1"),
	);
	expect(far).toEqual({ url: new URL("https://box.example:8080/a"), token: "t+1" });
	expect(addressed(new URL("http://127.0.0.1:8080/?token=t"))).toEqual({});
	expect(addressed(new URL("http://127.0.0.1:8080/#token=t"))).toEqual({
		url: new URL("http://127.0.0.1:8080/"),
		token: "t",
	});
	expect(addressed(new URL("https://studio.example/"))).toEqual({});
	expect(() => addressed(new URL("https://studio.example/#mixer=javascript:alert(1)"))).toThrow("https://");
});

test("the token leaves the address bar", () => {
	expect(stripped(new URL("http://127.0.0.1/?token=t&debug=1#mixer=x&token=t"))).toBe("/?debug=1");
	expect(stripped(new URL("http://127.0.0.1/?token=t"))).toBe("/");
});

test("a reload reconnects, but a token never goes to another mixer", () => {
	const target = { url: new URL("https://box.example/"), token: "t" };
	remember(storage, target);
	expect(resolve(new URL("https://studio.example/"), storage)).toEqual(target);
	expect(resolve(new URL("https://studio.example/#mixer=https://evil.example/"), storage)).toEqual({
		url: new URL("https://evil.example/"),
		token: undefined,
	});
	forget(storage);
	expect(resolve(new URL("https://studio.example/"), storage)).toEqual({});
});

test("the form says what is wrong with what was typed", () => {
	expect(entered(" https://box.example ", "t")).toEqual({ url: new URL("https://box.example/"), token: "t" });
	expect(() => entered("box", "t")).toThrow("not an address");
	expect(() => entered("https://box.example", " ")).toThrow("token");
});

test("a new local fragment supersedes the last mixer without sending it the new token", () => {
	remember(storage, { url: new URL("https://old.example/"), token: "old" });
	const page = new URL("http://127.0.0.1:8080/?token=ignored#token=a%2Bb%26c%23d");
	expect(resolve(page, storage)).toEqual({ url: new URL("http://127.0.0.1:8080/"), token: "a+b&c#d" });
	expect(stripped(page)).toBe("/");
});

test("form, fragment and remembered tokens all meet the mixer's limits", () => {
	const url = new URL("https://box.example/");
	for (const token of ["!#$%&'*+-.^_`|~09AZaz", "x".repeat(256)]) {
		expect(entered(url.href, token).token).toBe(token);
		expect(addressed(new URL(`#token=${encodeURIComponent(token)}`, url)).token).toBe(token);
	}
	for (const token of ["", " a", "a ", "a b", "a\n", "é", "x/y", "x,y", "x".repeat(257)]) {
		expect(() => entered(url.href, token)).toThrow("token");
		expect(() => addressed(new URL(`#token=${encodeURIComponent(token)}`, url))).toThrow("token");
		remember(storage, { url, token });
		expect(() => resolve(url, storage)).toThrow("token");
	}
});

test("RFC 9110 token characters survive the form, fragment and reload only for the chosen mixer", () => {
	const alphabet = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789!#$%&'*+-.^_`|~";
	const token = fc
		.array(fc.constantFrom(...alphabet), { minLength: 1, maxLength: 256 })
		.map((chars) => chars.join(""));
	const char = fc.integer({ min: 0, max: 127 }).map((n) => String.fromCharCode(n));
	void fc.assert(
		fc.property(token, fc.nat(65534), fc.string(), char, (token, port, path, character) => {
			const url = new URL(`https://box.example:${port + 1}/room/${encodeURIComponent(path)}`);
			const target = entered(url.href, token);
			const page = new URL("https://studio.example/");
			page.hash = new URLSearchParams({ mixer: url.href, token }).toString();
			expect(addressed(page)).toEqual({ url, token });
			remember(storage, target);
			page.hash = "";
			expect(resolve(page, storage)).toEqual({ url, token });
			const other = new URL(url);
			other.hostname = "other.example";
			page.hash = new URLSearchParams({ mixer: other.href }).toString();
			expect(resolve(page, storage).token).toBeUndefined();
			if (alphabet.includes(character)) expect(entered(url.href, character).token).toBe(character);
			else expect(() => entered(url.href, character)).toThrow("token");
		}),
	);
});
