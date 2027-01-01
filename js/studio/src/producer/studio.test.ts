import { expect, test } from "bun:test";
import { connect, Fake, item, state } from "./fake.ts";
import { Studio } from "./studio.ts";

async function studio(fake = new Fake()): Promise<{ fake: Fake; studio: Studio }> {
	return { fake, studio: new Studio(await connect(fake)) };
}

test("placing a guest off air sends one layer and nothing about their sound", async () => {
	const { fake, studio: it } = await studio(new Fake({ ...state(), off_air_scene: 2 }));
	await it.placeSource("Grace");
	expect(fake.commands).toEqual([
		{
			method: "POST",
			path: "scenes/2/items",
			body: { source: "Grace", rect: { x: 0, y: 0, width: 1920, height: 1080 } },
		},
	]);
	expect(it.selected.peek()).toBe(100);
	expect(fake.state.collection.audio.Grace).toBeUndefined();
});

test("a swapped source fits inside the old box, uncropped, in one edit", async () => {
	const square = { x: 100, y: 100, width: 400, height: 400 };
	const cropped = item(10, "clip", { rect: square, crop: { left: 0.2, top: 0, right: 0, bottom: 0 } });
	const { fake, studio: it } = await studio(new Fake(state({ scenes: [{ id: 1, name: "A", items: [cropped] }] })));
	it.selected.set(10);
	void it.swap("Grace");
	expect(it.mixer.show.peek()?.collection.scenes[0].items[0].source).toBe("Grace");
	await it.mixer.undo();
	expect(fake.commands[0]).toEqual({
		method: "PATCH",
		path: "items/10",
		body: {
			source: "Grace",
			rect: { x: 100, y: 188, width: 400, height: 225 },
			crop: { left: 0, top: 0, right: 0, bottom: 0 },
		},
	});
});

test("placing a source waits for its later portrait telemetry size", async () => {
	const initial = state({
		sources: {
			...state().collection.sources,
			Portrait: { kind: "broadcast", path: "guests/Portrait/camera.hang" },
		},
	});
	const { width: _, height: __, ...withoutSize } = initial.sources.Grace;
	initial.sources = { ...initial.sources, Portrait: { ...withoutSize, kind: "broadcast" } };
	const { fake, studio: it } = await studio(new Fake(initial));
	const placing = it.placeSource("Portrait");
	await Promise.resolve();
	await Promise.resolve();
	expect(fake.commands).toEqual([]);
	fake.state = {
		...fake.state,
		sources: {
			...fake.state.sources,
			Portrait: { ...fake.state.sources.Portrait, width: 1080, height: 1920 },
		},
	};
	fake.push();
	await placing;
	expect(fake.commands).toEqual([
		{
			method: "POST",
			path: "scenes/1/items",
			body: { source: "Portrait", rect: { x: 839, y: 324, width: 243, height: 432 } },
		},
	]);
});

test("a failed placement only rolls back an unplaced source at its creation revision", async () => {
	const fake = new Fake();
	fake.intercept = (call) => {
		if (call.method === "POST" && call.path === "scenes/1/items") return new Response(null, { status: 400 });
		return undefined;
	};
	const { studio: it } = await studio(fake);
	await expect(it.create("New", { kind: "color", color: "#ffffff" })).rejects.toBeDefined();
	expect(fake.commands.map(({ method, path }) => `${method} ${path}`)).toEqual([
		"PUT sources/New",
		"POST scenes/1/items",
		"DELETE sources/New",
	]);
});

test("a coalesced WebSocket state keeps source rollback at the creation revision", async () => {
	const fake = new Fake(undefined, { websocket: true });
	const { studio: it } = await studio(fake);
	fake.wsPush = false;
	fake.wsAckRevision = 1;
	const creating = it.create("New", { kind: "color", color: "#ffffff" });
	await Promise.resolve();
	fake.state = { ...fake.state, revision: 2 };
	fake.push();
	fake.wsError = { code: "invalid_input", message: "the placement is invalid" };
	await expect(creating).rejects.toMatchObject({ message: "the placement is invalid" });
	expect(fake.rpc.map(({ op, params }) => [op, params.expected_revision])).toEqual([
		["put_source", undefined],
		["add_item", undefined],
		["delete_source", 1],
	]);
});

test("a layer added over every scene goes to the top list, whatever is off air", async () => {
	const { fake, studio: it } = await studio(new Fake({ ...state(), off_air_scene: 2 }));
	await it.create("Bug", { kind: "color", color: "#ff0000" }, "top");
	it.patchSelected("hide the logo", { visible: false });
	it.removeSelected();
	await it.mixer.undo();
	expect(fake.commands.map(({ method, path }) => `${method} ${path}`)).toEqual([
		"PUT sources/Bug",
		"POST top/items",
		"PATCH items/100",
		"DELETE items/100",
		"POST undo",
	]);
});

test("a backdrop goes behind the scene without covering it on the way", async () => {
	const { fake, studio: it } = await studio();
	await it.create("Backdrop", { kind: "color", color: "#101820" });
	const commands = fake.commands;
	expect(commands[0].body).toEqual({ kind: "color", color: "#101820" });
	expect(commands[1].body).toMatchObject({
		source: "Backdrop",
		rect: { x: 0, y: 0, width: 1920, height: 1080 },
		index: 0,
		visible: true,
	});
	expect(typeof commands[1].body?.gesture).toBe("number");
});

test("editing or removing with nothing selected sends nothing", async () => {
	const { fake, studio: it } = await studio();
	it.patchSelected("move the layer", { visible: false });
	it.removeSelected();
	it.duplicateSelected();
	it.selected.set(999);
	it.removeSelected();
	expect(fake.commands).toEqual([]);
});

test("duplicating a scene uses one server operation", async () => {
	const { fake, studio: it } = await studio();
	await it.duplicateScene(1);
	expect(fake.commands).toEqual([{ method: "POST", path: "scenes/1/duplicate", body: {} }]);
});

test("a failure is said in words, with what to do about it", async () => {
	const { fake, studio: it } = await studio();
	fake.intercept = () => new Response(null, { status: 400 });
	it.act("invite Grace", it.mixer.invite("Grace"), "Start the mixer with --room.");
	while (it.notices.peek().length === 0) await it.notices.changed();
	expect(it.notices.peek()[0].text).toBe(
		"Could not invite Grace: the mixer refused it. Start the mixer with --room.",
	);
});

test("adding something with no scene open sends nothing, rather than a source no layer shows", async () => {
	const { fake, studio: it } = await studio(new Fake({ ...state(), program_scene: null }));
	await expect(it.create("New", { kind: "color", color: "#ffffff" })).rejects.toThrow("pick a scene first");
	expect(fake.commands).toEqual([]);
});
