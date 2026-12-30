import { expect, onTestFinished, test } from "bun:test";
import { Signal } from "@moq/signals";
import { connect, Fake } from "./fake.ts";
import { Preview, type PreviewOptions } from "./preview.ts";

const MOQ = {
	mode: "moq",
	url: "/api/v1/moq",
	program: "program",
	off_air: "off-air",
	frame: "/api/v1/preview/frame",
	token: "read-only",
};

/** A fake mixer offering `descriptor`, and a stage over it whose player only shows what `ready` says. */
async function stage(descriptor: unknown) {
	const fake = new Fake();
	fake.intercept = ({ path }) => (path === "preview" ? new Response(JSON.stringify(descriptor)) : undefined);
	const mixer = await connect(fake);
	const ready = new Signal(false);
	const played: unknown[] = [];
	const painted = new Signal(0);
	const options: PreviewOptions = {
		mixer,
		play: (offer, _refresh) => {
			played.push(offer);
			return { ready, close: () => played.push("closed") };
		},
		paint: async () => painted.update((count) => count + 1),
		visible: new Signal(true),
	};
	const preview = new Preview(options);
	onTestFinished(() => preview.close());
	const painting = async (more: number) => {
		const goal = painted.peek() + more;
		while (painted.peek() < goal) await painted.changed();
	};
	return { fake, preview, ready, played, painted, painting };
}

test("a refused MoQ connection still shows authenticated JPEGs", async () => {
	const { fake, preview, played, painting } = await stage(MOQ);
	await painting(3);
	expect(preview.mode.peek()).toBe("frame");
	expect(preview.error.peek()).toBeUndefined();
	// It was offered MoQ and tried it, with the read-only token rather than the producer's.
	expect(played).toEqual([MOQ]);
	const frames = fake.calls.flatMap(({ path }, index) => (path === "preview/frame" ? [fake.headers[index]] : []));
	expect(frames.length).toBeGreaterThanOrEqual(3);
	for (const headers of frames) expect(headers.get("Authorization")).toBe("Bearer secret");
});

test("JPEGs stop once MoQ plays, and come back when it stalls", async () => {
	const { preview, ready, painted, painting } = await stage(MOQ);
	await painting(1);
	ready.set(true);
	while (preview.mode.peek() !== "moq") await preview.mode.changed();
	await Bun.sleep(150);
	const count = painted.peek();
	await Bun.sleep(300);
	expect(painted.peek()).toBe(count);

	ready.set(false);
	await painting(2);
	expect(preview.mode.peek()).toBe("frame");
});

test("a scene open off air switches the private player to its off-air route", async () => {
	const { fake, preview, ready, played } = await stage(MOQ);
	ready.set(true);
	while (preview.mode.peek() !== "moq") await preview.mode.changed();
	fake.state = { ...fake.state, revision: 1, off_air_scene: 2 };
	fake.push();
	await Bun.sleep(100);
	expect(preview.mode.peek()).toBe("moq");
	expect(played.at(-1)).toMatchObject({ ...MOQ, token: "read-only" });
});

test("a mixer without a private preview never starts a player", async () => {
	const { played, painting } = await stage({ mode: "frame", url: "/api/v1/preview/frame" });
	await painting(2);
	expect(played).toEqual([]);
});
