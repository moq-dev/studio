import { expect, onTestFinished, test } from "bun:test";
import { Mixer } from "./api.ts";
import { connect, Fake, RECT, state } from "./producer/fake.ts";
import { audio, hearing, milliseconds } from "./producer/state.ts";

const rects = (mixer: Mixer) => mixer.show.peek()?.collection.scenes[0].items[0].rect;

test("connects with a bearer header and a subprotocol, keeping the token out of the address", async () => {
	const fake = new Fake();
	await connect(fake);
	expect(fake.calls[0]).toEqual({ method: "GET", path: "state" });
	expect(fake.headers[0].get("Authorization")).toBe("Bearer secret");
	expect(fake.protocols).toEqual([["bearer", "secret"]]);
	expect(fake.sockets[0].url).toBe("wss://mixer.example/studio/api/v1/ws");
});

test("a token named bearer still offers two distinct protocols", async () => {
	const fake = new Fake();
	const mixer = new Mixer({ url: new URL("https://mixer.example/"), token: "bearer" }, fake.transport);
	onTestFinished(() => mixer.close());
	while (mixer.status.peek() !== "connected") await mixer.status.changed();
	expect(fake.protocols).toEqual([["Bearer", "bearer"]]);
	expect(fake.sockets[0].url).toBe("wss://mixer.example/api/v1/ws");
});

test("a refused token stops, and waits for another", async () => {
	const fake = new Fake();
	fake.intercept = () => new Response(null, { status: 401 });
	const mixer = new Mixer({ url: new URL("https://mixer.example/"), token: "old" }, fake.transport);
	onTestFinished(() => mixer.close());
	while (mixer.status.peek() !== "unauthorized") await mixer.status.changed();
	expect(fake.sockets).toHaveLength(0);
	await Bun.sleep(300);
	expect(fake.calls).toHaveLength(1);
});

test("reconnects to a restarted mixer, whose revisions start over", async () => {
	const fake = new Fake({ ...state(), revision: 90 });
	const mixer = await connect(fake);
	expect(mixer.show.peek()?.revision).toBe(90);

	fake.state = { ...state(), revision: 1, program_scene: 2 };
	fake.sockets[0].onclose?.({} as CloseEvent);
	while (mixer.status.peek() !== "disconnected") await mixer.status.changed();
	// The last known show stays up while the page redials.
	expect(mixer.show.peek()?.revision).toBe(90);
	while (mixer.status.peek() !== "connected") await mixer.status.changed();
	expect(mixer.show.peek()).toMatchObject({ revision: 1, program_scene: 2 });
});

test("a drag shows at once, merges behind a slow mixer, and ends where the pointer did", async () => {
	const fake = new Fake();
	const mixer = await connect(fake);
	const slow = Promise.withResolvers<undefined>();
	fake.intercept = () => slow.promise as never;

	const steps = Array.from({ length: 20 }, (_, x) => mixer.patchItem(10, { rect: { ...RECT, x } }, 7));
	expect(rects(mixer)?.x).toBe(19);
	// The mixer's own news of an older place never pulls the layer back from the pointer.
	fake.state = { ...fake.state, revision: 1 };
	fake.push();
	expect(rects(mixer)?.x).toBe(19);

	slow.resolve(undefined);
	await Promise.all(steps);
	expect(fake.commands).toEqual([
		{ method: "PATCH", path: "items/10", body: { rect: { ...RECT, x: 0 }, gesture: 7 } },
		{ method: "PATCH", path: "items/10", body: { rect: { ...RECT, x: 19 }, gesture: 7 } },
	]);
	expect(rects(mixer)?.x).toBe(19);
});

test("a refused edit falls back to what the mixer has", async () => {
	const fake = new Fake();
	const mixer = await connect(fake);
	fake.intercept = () => new Response(null, { status: 400 });
	const edit = mixer.patchItem(10, { rect: { ...RECT, x: 500 } });
	expect(rects(mixer)?.x).toBe(500);
	await expect(edit).rejects.toMatchObject({ status: 400 });
	expect(rects(mixer)).toEqual(RECT);
});

test("structured server errors surface their safe message and code", async () => {
	const fake = new Fake();
	const mixer = await connect(fake);
	fake.intercept = () =>
		new Response(JSON.stringify({ error: { code: "invalid_input", message: "the control request is invalid" } }), {
			status: 400,
		});
	await expect(mixer.patchItem(10, { visible: false })).rejects.toMatchObject({
		status: 400,
		code: "invalid_input",
		message: "the control request is invalid",
	});
});

test("an open WebSocket acknowledges a command before its state push", async () => {
	const fake = new Fake(undefined, { websocket: true });
	const mixer = await connect(fake);
	fake.wsPush = false;
	const edit = mixer.patchItem(10, { rect: { ...RECT, x: 500 } });
	let settled = false;
	void edit.then(
		() => {
			settled = true;
		},
		() => {
			settled = true;
		},
	);
	await Promise.resolve();
	await Promise.resolve();
	expect(settled).toBe(false);
	expect(fake.rpc.at(-1)?.op).toBe("patch_item");
	expect(fake.calls.filter(({ method, path }) => method === "PATCH" && path === "items/10")).toEqual([]);
	fake.push();
	await edit;
	expect(rects(mixer)?.x).toBe(500);
});

test("a rejected WebSocket command is not retried over HTTP", async () => {
	const fake = new Fake(undefined, { websocket: true });
	const mixer = await connect(fake);
	fake.wsError = { code: "invalid_input", message: "the control request is invalid" };
	await expect(mixer.patchItem(10, { visible: false })).rejects.toMatchObject({
		status: 400,
		code: "invalid_input",
		message: "the control request is invalid",
		sent: true,
	});
	expect(fake.calls.filter(({ method, path }) => method === "PATCH" && path === "items/10")).toEqual([]);
});

test("put_source carries its edit gesture over WebSocket", async () => {
	const fake = new Fake(undefined, { websocket: true });
	const mixer = await connect(fake);
	await mixer.putSource("clip", { kind: "media", path: "clip.mp4" }, 41);
	expect(fake.rpc.at(-1)).toMatchObject({
		op: "put_source",
		params: {
			name: "clip",
			source: { kind: "media", path: "clip.mp4" },
			gesture: 41,
		},
	});
});

test("a WebSocket acknowledgement waits for its operational revision", async () => {
	const fake = new Fake(undefined, { websocket: true });
	const mixer = await connect(fake);
	fake.wsPush = false;
	fake.wsAckOpsRevision = 1;
	const edit = mixer.patchItem(10, { visible: false });
	let settled = false;
	void edit.then(
		() => {
			settled = true;
		},
		() => {
			settled = true;
		},
	);
	fake.push();
	await new Promise<void>((resolve) => setTimeout(resolve, 0));
	expect(settled).toBe(false);
	fake.state = { ...fake.state, ops_revision: 1 };
	fake.pushOps();
	await edit;
});

test("undo waits for the drag before it, and separate drags stay separate", async () => {
	const fake = new Fake();
	const mixer = await connect(fake);
	await Promise.all([
		mixer.patchItem(10, { rect: { ...RECT, x: 1 } }, 1),
		mixer.patchItem(10, { rect: { ...RECT, x: 2 } }, 2),
		mixer.undo(),
	]);
	expect(fake.commands.map(({ path, body }) => [path, body?.gesture])).toEqual([
		["items/10", 1],
		["items/10", 2],
		["undo", undefined],
	]);
});

test("panic is one request that overtakes a stuck edit, even mid-transition", async () => {
	const fake = new Fake();
	const mixer = await connect(fake);
	const stuck = Promise.withResolvers<undefined>();
	fake.intercept = ({ path }) => (path === "panic" ? undefined : (stuck.promise as never));
	const take = mixer.take(2);
	const edit = mixer.patchItem(10, { visible: false });
	fake.calls.length = 0;

	await mixer.panic();
	expect(fake.calls).toEqual([{ method: "POST", path: "panic" }]);
	expect(mixer.show.peek()?.program_scene).toBeNull();
	stuck.resolve(undefined);
	await Promise.all([take, edit]);
});

test("nothing still waiting is sent after panic, so no voice comes back on air", async () => {
	const fake = new Fake();
	const mixer = await connect(fake);
	const stuck = Promise.withResolvers<undefined>();
	fake.intercept = ({ path }) => (path === "panic" ? undefined : (stuck.promise as never));
	const sent = mixer.patchItem(10, { locked: true });
	const hear = mixer.hear("Grace", true);
	const show = mixer.patchItem(20, { visible: true }, 3);
	const refused = Promise.allSettled([hear, show]);

	await mixer.panic();
	expect((await refused).map(({ status }) => status)).toEqual(["rejected", "rejected"]);
	expect(mixer.show.peek()?.collection.audio.Grace).toBeUndefined();
	stuck.resolve(undefined);
	await sent;
	await mixer.undo();
	expect(fake.commands.map(({ path }) => path)).toEqual(["items/10", "panic", "undo"]);
});

test("media plays and stops by its own commands, and loops by its source", async () => {
	const fake = new Fake();
	const mixer = await connect(fake);
	await mixer.play("clip");
	await mixer.stop("clip");
	await mixer.putSource("clip", { kind: "media", path: "clip.mp4", loop: true });
	expect(fake.commands).toEqual([
		{ method: "POST", path: "sources/clip/play" },
		{ method: "POST", path: "sources/clip/stop" },
		{ method: "PUT", path: "sources/clip", body: { kind: "media", path: "clip.mp4", loop: true } },
	]);
});

test("only creation needs to address the top layer", async () => {
	const fake = new Fake();
	const mixer = await connect(fake);
	expect(await mixer.addItem("top", { source: "clip", rect: RECT })).toBe(100);
	await mixer.patchItem(20, { index: 1 });
	await mixer.removeItem(20);
	expect(fake.commands).toEqual([
		{ method: "POST", path: "top/items", body: { source: "clip", rect: RECT } },
		{ method: "PATCH", path: "items/20", body: { index: 1 } },
		{ method: "DELETE", path: "items/20" },
	]);
});

test("scene duplication uses its atomic route", async () => {
	const fake = new Fake();
	const mixer = await connect(fake);
	await mixer.duplicateScene(1);
	expect(fake.commands).toEqual([{ method: "POST", path: "scenes/1/duplicate", body: {} }]);
});

test("Hear off sends both fields at once and stays off from A to B to A", async () => {
	const fake = new Fake();
	const mixer = await connect(fake);
	const heard = () => {
		const show = mixer.show.peek();
		return show && hearing(show, "clip");
	};
	expect(heard()).toBe(true);
	const off = mixer.hear("clip", false);
	expect(heard()).toBe(false);
	await off;
	await mixer.take(2);
	await mixer.take(1);
	expect(mixer.show.peek()?.collection.audio.clip.heard).toBe(true);
	expect(heard()).toBe(false);
	await mixer.hear("clip", true);
	expect(heard()).toBe(true);
	expect(fake.commands.filter(({ path }) => path === "audio/clip").map(({ body }) => body)).toEqual([
		{ heard: false, muted: true },
		{ heard: true, muted: false },
	]);
});

test("closing drops the edits still waiting and the one in flight, over HTTP and the socket alike", async () => {
	for (const websocket of [false, true]) {
		const fake = new Fake(undefined, { websocket });
		const mixer = await connect(fake);
		const stuck = Promise.withResolvers<undefined>();
		fake.intercept = () => stuck.promise as never;
		fake.wsPush = false;
		const edits = Promise.allSettled([
			mixer.patchItem(10, { visible: false }),
			mixer.hear("Grace", true),
			mixer.addScene("C"),
		]);
		const calls = fake.calls.length;
		mixer.close();
		expect((await edits).map(({ status }) => status)).toEqual(["rejected", "rejected", "rejected"]);
		await expect(mixer.patchItem(10, { visible: true })).rejects.toBeDefined();
		await expect(mixer.take(1)).rejects.toBeDefined();
		await Bun.sleep(60);
		expect(fake.calls).toHaveLength(calls);
		expect(fake.rpc).toHaveLength(websocket ? 1 : 0);
	}
});

test("a refused edit takes back only itself, while a later one to the same layer still waits", async () => {
	const fake = new Fake();
	const mixer = await connect(fake);
	const answers = [Promise.withResolvers<Response | undefined>(), Promise.withResolvers<Response | undefined>()];
	let next = 0;
	fake.intercept = () => answers[next++].promise as never;
	const first = mixer.patchItem(10, { rect: { ...RECT, x: 500 } }, 1);
	const second = mixer.patchItem(10, { visible: false }, 2);
	const shown = () => mixer.show.peek()?.collection.scenes[0].items[0];
	expect(shown()).toMatchObject({ rect: { x: 500 }, visible: false });

	answers[0].resolve(new Response(null, { status: 400 }));
	await expect(first).rejects.toMatchObject({ status: 400 });
	expect(shown()).toMatchObject({ rect: RECT, visible: false });
	answers[1].resolve(undefined);
	await second;
	expect(shown()).toMatchObject({ rect: RECT, visible: false });
});

test("a delay in milliseconds shows at once as the duration the mixer writes", async () => {
	const fake = new Fake();
	const mixer = await connect(fake);
	const delay = () => {
		const show = mixer.show.peek();
		return show && milliseconds(audio(show, "clip").delay);
	};
	const edit = mixer.patchAudio("clip", { delay: 120 }, 5);
	expect(delay()).toBe(120);
	fake.intercept = () => new Response(null, { status: 400 });
	await Promise.allSettled([edit]);
	expect(fake.commands[0].body).toEqual({ delay: 120, gesture: 5 });
});

test("an answer older than the socket's news never becomes what a later command returns", async () => {
	const fake = new Fake(undefined, { websocket: true });
	const mixer = await connect(fake);
	const late = Promise.withResolvers<Response>();
	fake.intercept = () => late.promise;
	const take = mixer.take(2);
	const old = fake.state;
	fake.state = { ...old, revision: 7, program_scene: 2 };
	fake.push();
	late.resolve(new Response(JSON.stringify({ ...old, revision: 3 })));
	await take;
	expect(mixer.show.peek()).toMatchObject({ revision: 7, program_scene: 2 });
	// Answered from what is known, before the socket says anything more.
	fake.wsPush = false;
	fake.wsAckRevision = 7;
	expect(await mixer.hear("clip", true)).toMatchObject({ revision: 7, program_scene: 2 });
});
