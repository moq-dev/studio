import { expect, onTestFinished, test } from "bun:test";
import { Duration } from "@moq/clock";
import { Manual } from "@moq/clock/test";
import * as Net from "@moq/net";
import { Signal } from "@moq/signals";
import { follow, path } from "./renew.ts";

/** A token frame starting the group at `key`, since the token track has no timescale. */
const frame = (text: string, key: number) => ({
	payload: new TextEncoder().encode(text),
	timestamp: Net.Time.Timestamp.unscaled(key),
});

/** The token track on `route`, which a fresh route has yet to create. */
function track_(route: Net.Origin.Route): Net.Track.Producer {
	const track = route.broadcast.createTrack("token");
	if (!track) throw new Error("token track already exists");
	return track;
}

/** Resolve once `tokens` holds `count` entries. */
async function received(tokens: Signal<string[]>, count: number): Promise<string[]> {
	for (;;) {
		const now = tokens.peek();
		if (now.length >= count) return now;
		await tokens.changed();
	}
}

test("each token the studio publishes reaches the page, and only for its own name and generation", async () => {
	const origin = new Net.Origin.Producer();
	const tokens = new Signal<string[]>([]);
	const renewal = follow(new Signal<Net.Origin.Reader | undefined>(origin), path("alice", 0), (token) =>
		tokens.update((all) => [...all, token]),
	);

	for (const [name, generation] of [
		["bob", 0],
		["alice", 1],
	] as const) {
		const other = origin.route(path(name, generation), { hidden: true });
		track_(other).writeFrame(frame(`${name} ${generation}`, 0));
		other.announce();
	}

	const publication = origin.route(path("alice", 0), { hidden: true });
	const track = track_(publication);
	track.writeFrame(frame("first", 0));
	publication.announce();
	expect(await received(tokens, 1)).toEqual(["first"]);

	track.writeFrame(frame("second", 1));
	expect(await received(tokens, 2)).toEqual(["first", "second"]);

	renewal.close();
	origin.close();
});

test("a group superseded before it completes does not end the renewals", async () => {
	const origin = new Net.Origin.Producer();
	const tokens = new Signal<string[]>([]);
	const renewal = follow(new Signal<Net.Origin.Reader | undefined>(origin), path("alice", 0), (token) =>
		tokens.update((all) => [...all, token]),
	);

	const publication = origin.route(path("alice", 0), { hidden: true });
	const track = track_(publication);
	track.writeFrame(frame("first", 0));
	publication.announce();
	expect(await received(tokens, 1)).toEqual(["first"]);
	// Its token opened but never written, as when the studio stops partway through one,
	// so the page is reading it when the next arrives.
	const partial = track.appendFrame({ size: 4, timestamp: Net.Time.Timestamp.unscaled(1) });
	for (let turn = 0; turn < 10; turn++) await new Promise((resolve) => setTimeout(resolve));
	track.writeFrame(frame("next", 2));
	expect(await received(tokens, 2)).toEqual(["first", "next"]);
	track.writeFrame(frame("last", 3));
	expect(await received(tokens, 3)).toEqual(["first", "next", "last"]);

	partial.abort();
	renewal.close();
	origin.close();
});

test("a transient stream error resubscribes before the next token", async () => {
	const clock = new Manual();
	onTestFinished(clock.install().close);
	const origin = new Net.Origin.Producer();
	const tokens = new Signal<string[]>([]);
	const errors: unknown[] = [];
	const renewal = follow(
		new Signal<Net.Origin.Reader | undefined>(origin),
		path("alice", 0),
		(token) => tokens.update((all) => [...all, token]),
		{ onError: (error) => errors.push(error) },
	);

	const publication = origin.route(path("alice", 0), { hidden: true });
	const first = track_(publication);
	first.writeFrame(frame("first", 0));
	publication.announce();
	expect(await received(tokens, 1)).toEqual(["first"]);

	first.close();
	const replacement = track_(publication);
	replacement.writeFrame(frame("second", 1));
	await clock.advance(Duration.millis(199));
	expect(tokens.peek()).toEqual(["first"]);
	await clock.advance(Duration.millis(1));
	expect(await received(tokens, 2)).toEqual(["first", "second"]);
	expect(errors).toHaveLength(1);
	expect(errors[0]).toBeInstanceOf(Error);

	renewal.close();
	origin.close();
});
