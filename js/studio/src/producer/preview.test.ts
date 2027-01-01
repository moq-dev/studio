import { expect, onTestFinished, test } from "bun:test";
import { yieldNow } from "@moq/clock";
import { Signal } from "@moq/signals";
import { connect, Fake } from "./fake.ts";
import { Preview, type PreviewOptions, paint, previewRoute } from "./preview.ts";

const MOQ = {
	mode: "moq",
	url: "/api/v1/moq",
	program: "program",
	off_air: "off-air",
	frame: "/api/v1/preview/frame",
	token: "read-only",
} as const;

/** A fake mixer offering `descriptor`, and a stage over it whose player only shows what `ready` says. */
async function stage(descriptor: unknown, frame?: () => Response | Promise<Response>) {
	const fake = new Fake();
	fake.intercept = ({ path }) => {
		if (path === "preview") return new Response(JSON.stringify(descriptor));
		return path === "preview/frame" ? frame?.() : undefined;
	};
	const mixer = await connect(fake);
	const ready = new Signal(false);
	const played: unknown[] = [];
	const switched: string[] = [];
	const painted = new Signal(0);
	const options: PreviewOptions = {
		mixer,
		play: (offer, _refresh) => {
			played.push(offer);
			return {
				ready,
				switch: (broadcast) => switched.push(broadcast),
				close: () => played.push("closed"),
			};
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
	return { fake, preview, ready, played, switched, painted, painting };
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

test("the player starts on the program, and follows a scene open off air there and back", async () => {
	const { fake, preview, ready, played, switched } = await stage(MOQ);
	ready.set(true);
	while (preview.mode.peek() !== "moq") await preview.mode.changed();
	const open = async (revision: number, off_air_scene: number | null) => {
		fake.state = { ...fake.state, revision, off_air_scene };
		fake.push();
		for (let turn = 0; turn < 5; turn++) await yieldNow();
	};
	expect(new Set(switched)).toEqual(new Set(["program"]));
	await open(1, 2);
	expect(switched.at(-1)).toBe("off-air");
	await open(2, null);
	expect(switched.at(-1)).toBe("program");
	// All over the one connection.
	expect(preview.mode.peek()).toBe("moq");
	expect(played).toEqual([MOQ]);
});

test("a JPEG that failed never covers the video, even when it fails after the video starts", async () => {
	const pending: PromiseWithResolvers<Response>[] = [];
	const { preview, ready } = await stage(MOQ, () => {
		pending.push(Promise.withResolvers<Response>());
		return pending[pending.length - 1].promise;
	});
	while (pending.length < 1) await Bun.sleep(5);
	pending[0].resolve(new Response(null, { status: 500 }));
	while (!preview.error.peek()) await preview.error.changed();

	while (pending.length < 2) await Bun.sleep(5);
	ready.set(true);
	while (preview.mode.peek() !== "moq") await preview.mode.changed();
	expect(preview.error.peek()).toBeUndefined();
	pending[1].resolve(new Response(null, { status: 500 }));
	for (let turn = 0; turn < 5; turn++) await yieldNow();
	expect(preview.error.peek()).toBeUndefined();
});

test("showing JPEGs leaves no abort listener behind from one to the next", async () => {
	const add = AbortSignal.prototype.addEventListener;
	const remove = AbortSignal.prototype.removeEventListener;
	onTestFinished(() => {
		AbortSignal.prototype.addEventListener = add;
		AbortSignal.prototype.removeEventListener = remove;
	});
	const held = new Map<AbortSignal, Set<unknown>>();
	AbortSignal.prototype.addEventListener = function (this: AbortSignal, ...args: Parameters<typeof add>) {
		held.set(this, (held.get(this) ?? new Set()).add(args[1]));
		return add.apply(this, args);
	} as typeof add;
	AbortSignal.prototype.removeEventListener = function (this: AbortSignal, ...args: Parameters<typeof remove>) {
		held.get(this)?.delete(args[1]);
		return remove.apply(this, args);
	} as typeof remove;
	const { painting } = await stage({ mode: "frame", url: "/api/v1/preview/frame" });
	await painting(6);
	// The signals of single requests come and go with them. Only a long-lived one can pile up.
	expect(Math.max(...[...held.values()].map((listeners) => listeners.size))).toBeLessThanOrEqual(2);
});

test("a picture is released even when it cannot be drawn", async () => {
	let closed = 0;
	const picture = { width: 2, height: 2, close: () => closed++ };
	const { createImageBitmap } = globalThis;
	onTestFinished(() => void Object.assign(globalThis, { createImageBitmap }));
	Object.assign(globalThis, { createImageBitmap: async () => picture });
	const canvas = {
		getContext: () => {
			throw new Error("lost");
		},
	} as unknown as HTMLCanvasElement;
	await expect(paint(canvas, new Blob())).rejects.toThrow("lost");
	expect(closed).toBe(1);
});

test("a mixer without a private preview never starts a player", async () => {
	const { played, painting } = await stage({ mode: "frame", url: "/api/v1/preview/frame" });
	await painting(2);
	expect(played).toEqual([]);
});

test("before the selection is computed the stage never requests off-air", () => {
	expect(previewRoute(MOQ, undefined)).toBe(MOQ.program);
	expect(previewRoute(MOQ, false)).toBe(MOQ.program);
	expect(previewRoute(MOQ, true)).toBe(MOQ.off_air);
});
