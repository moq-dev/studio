import { expect, onTestFinished, spyOn, test } from "bun:test";
import { Duration, yieldNow } from "@moq/clock";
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

test("each renewal group is released on success, supersession and Leave", async () => {
	const reads = spyOn(Net.Group.Consumer.prototype, "readFrame");
	const closes = spyOn(Net.Group.Consumer.prototype, "close");
	onTestFinished(() => {
		reads.mockRestore();
		closes.mockRestore();
	});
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
	await yieldNow();
	expect(reads).toHaveBeenCalledTimes(2);
	track.writeFrame(frame("next", 2));
	expect(await received(tokens, 2)).toEqual(["first", "next"]);
	track.writeFrame(frame("last", 3));
	expect(await received(tokens, 3)).toEqual(["first", "next", "last"]);

	const pending = track.appendFrame({ size: 4, timestamp: Net.Time.Timestamp.unscaled(4) });
	await yieldNow();
	expect(reads).toHaveBeenCalledTimes(5);
	for (const group of reads.mock.contexts.slice(0, 4)) expect(closes.mock.contexts).toContain(group);
	expect(closes.mock.contexts).not.toContain(reads.mock.contexts[4]);

	renewal.close();
	await yieldNow();
	expect(closes.mock.contexts).toContain(reads.mock.contexts[4]);
	partial.abort();
	pending.abort();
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

test("a failed initial subscribe and repeated resubscribe throws back off until a token arrives", async () => {
	const clock = new Manual();
	onTestFinished(clock.install().close);
	const origin = new Net.Origin.Producer();
	const publication = origin.route(path("alice", 0), { hidden: true });
	const first = track_(publication);
	first.writeFrame(frame("first", 0));
	publication.announce();

	const refused = new Error("subscription refused");
	const refuse = () => {
		throw refused;
	};
	const subscribe = spyOn(Net.Track.Consumer.prototype, "subscribe")
		.mockImplementationOnce(refuse)
		.mockImplementationOnce(refuse);
	onTestFinished(() => subscribe.mockRestore());
	const tokens: string[] = [];
	const errors: unknown[] = [];
	const renewal = follow(new Signal(origin), path("alice", 0), (token) => tokens.push(token), {
		onError: (error) => errors.push(error),
	});
	await clock.advance(Duration.millis(199));
	expect(errors).toEqual([refused]);
	await clock.advance(Duration.millis(1));
	expect(errors).toEqual([refused, refused]);
	await clock.advance(Duration.millis(399));
	expect(tokens).toEqual([]);
	await clock.advance(Duration.millis(1));
	expect(tokens).toEqual(["first"]);

	// A delivered token resets the backoff, even if the next retry itself throws.
	subscribe.mockImplementationOnce(refuse);
	first.close();
	track_(publication).writeFrame(frame("second", 1));
	await clock.advance(Duration.millis(200));
	expect(errors.at(-1)).toBe(refused);
	expect(tokens).toEqual(["first"]);
	await clock.advance(Duration.millis(400));
	expect(tokens).toEqual(["first", "second"]);
	renewal.close();
	origin.close();
});

test("closing the followed broadcast reports that renewal stopped", async () => {
	const origin = new Net.Origin.Producer();
	const closed: number[] = [];
	const renewal = follow(new Signal<Net.Origin.Reader | undefined>(origin), path("alice", 0), () => {}, {
		onClose: () => closed.push(1),
	});
	const publication = origin.route(path("alice", 0), { hidden: true });
	track_(publication);
	publication.announce();
	await yieldNow();
	renewal.close();
	await yieldNow();
	expect(closed).toEqual([1]);
	origin.close();
});
