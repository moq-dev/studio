import { expect, test } from "bun:test";
import { present } from "./ticket.ts";

test("the first dial presents the ticket in hand, and each later one asks for its own", async () => {
	const presented: (readonly string[])[] = [];
	const asked: number[] = [];
	let left = 3;
	const next = async () => {
		if (left-- === 0) return undefined;
		const signal = new AbortController().signal;
		return { signal, present: (tokens: readonly string[]) => presented.push(tokens) } as never;
	};
	await present({ next }, "offered", async () => {
		asked.push(presented.length);
		return { token: `fresh ${asked.length}` };
	});
	expect(presented).toEqual([["offered"], ["fresh 1"], ["fresh 2"]]);
	expect(asked).toEqual([1, 2]);
});
