import { expect, onTestFinished, test } from "bun:test";
import { yieldNow } from "@moq/clock";
import { Effect, Signal } from "@moq/signals";
import { feedError } from "./feed.ts";

/** A player whose parts fail when told to. Without a canvas, touching its video is a mistake. */
function player(canvas: object | undefined) {
	const error = () => ({ out: { error: new Signal<Error | undefined>(undefined) } });
	const [broadcast, renderer] = [error(), error()];
	const [audio, video] = [
		{ ...error(), source: error() },
		{ ...error(), source: error() },
	];
	const show = {
		in: { video: { canvas: new Signal(canvas) } },
		broadcast,
		audio,
		get video() {
			if (!canvas) throw new Error("started the video decoder");
			return video;
		},
		get renderer() {
			if (!canvas) throw new Error("started the video renderer");
			return renderer;
		},
	};
	const effect = new Effect();
	onTestFinished(() => effect.close());
	const said = { now: undefined as string | undefined };
	effect.run((effect) => {
		said.now = feedError(effect, show as never);
	});
	return { said, audio, video };
}

test("a host hears why the return feed is silent, without its video being started", async () => {
	const { said, audio } = player(undefined);
	await yieldNow();
	expect(said.now).toBeUndefined();
	audio.out.error.set(new Error("no codec"));
	await yieldNow();
	expect(said.now).toBe("Return feed audio decoder failed: no codec. Leave and rejoin to try again.");
	audio.out.error.set(undefined);
	await yieldNow();
	expect(said.now).toBeUndefined();
});

test("a guest is told when the picture fails too", async () => {
	const { said, video } = player({});
	video.source.out.error.set(new Error("gone"));
	await yieldNow();
	expect(said.now).toContain("video source failed: gone");
});
