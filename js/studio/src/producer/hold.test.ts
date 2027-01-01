import { expect, onTestFinished, test } from "bun:test";
import { Duration, yieldNow } from "@moq/clock";
import { Manual } from "@moq/clock/test";
import { Effect, Signal } from "@moq/signals";
import { GAP_LIMIT, hold } from "./hold.ts";

const settle = async () => {
	for (let turn = 0; turn < 5; turn++) await yieldNow();
};

/** A player showing a picture, and every value `ready` takes from there. */
async function playing() {
	const clock = new Manual();
	onTestFinished(clock.install().close);
	const effect = new Effect();
	onTestFinished(() => effect.close());
	const showing = new Signal(false);
	const healthy = new Signal(true);
	const ready = hold(effect, showing, healthy);
	await settle();
	expect(ready.peek()).toBe(false);
	showing.set(true);
	await settle();
	const seen: boolean[] = [];
	effect.run((effect) => void seen.push(effect.get(ready)));
	await settle();
	expect(seen).toEqual([true]);
	const set = async (signal: Signal<boolean>, value: boolean) => {
		signal.set(value);
		await settle();
	};
	const pass = async (duration: Duration) => {
		await clock.advance(duration);
		await settle();
	};
	return { showing, healthy, seen, set, pass };
}

const almost = GAP_LIMIT.sub(Duration.millis(1));

test("a gap shorter than the limit keeps the stage, however many there are", async () => {
	const { showing, seen, set, pass } = await playing();
	for (let turn = 0; turn < 3; turn++) {
		await set(showing, false);
		await pass(almost);
		await set(showing, true);
		await pass(GAP_LIMIT);
	}
	expect(seen).toEqual([true]);
});

test("a picture that stays away gives up the stage at the limit, and takes it back", async () => {
	const { showing, seen, set, pass } = await playing();
	await set(showing, false);
	await pass(almost);
	expect(seen).toEqual([true]);
	await pass(Duration.millis(1));
	expect(seen).toEqual([true, false]);
	await set(showing, true);
	expect(seen).toEqual([true, false, true]);
});

test("a connection or decoder that fails gives up the stage at once, until a new picture", async () => {
	const { showing, healthy, seen, set } = await playing();
	await set(showing, false);
	await set(healthy, false);
	expect(seen).toEqual([true, false]);
	await set(healthy, true);
	expect(seen).toEqual([true, false]);
	await set(showing, true);
	expect(seen).toEqual([true, false, true]);
});
