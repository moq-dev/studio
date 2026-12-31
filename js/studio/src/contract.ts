// Run by the Rust router test. Every request uses the real Mixer encoder.
// Keep the state socket open in both passes, disabling sends for HTTP fallback.
import { strict as assert } from "node:assert";
import { Mixer, RequestError, type Transport } from "./api.ts";
import { parse } from "./join/link.ts";
import { RECT, state } from "./producer/fake.ts";
import { EMPTY, type Message, reduce, type State } from "./producer/state.ts";

const target = { url: new URL(Bun.argv[2]), token: "api-token" };
const fixture = state();
const tick = Promise.withResolvers<Extract<Message, { type: "tick" }>>();
const ops = Promise.withResolvers<Extract<Message, { type: "ops" }>>();
const commands = new Set<string>();
const acks = new Set<string>();

function transport(ws: boolean): Transport {
	return {
		fetch: (url, init) => fetch(url, init),
		socket(url, protocols) {
			const socket = new WebSocket(url, protocols);
			socket.addEventListener("message", (event) => {
				const message = JSON.parse(event.data);
				switch (message.type) {
					case "tick":
						if (message.sources?.clip) tick.resolve(message);
						break;
					case "ops":
						if (message.guests?.Contract?.invited) ops.resolve(message);
						break;
					case "ack":
						assert.equal(typeof message.ok, "boolean");
						if (message.ok) {
							assert.equal(typeof message.revision, "number");
							assert.equal(typeof message.ops_revision, "number");
						}
						acks.add(message.id);
						break;
					case "state":
						assert.equal(message.version, 1);
						break;
					default:
						throw new Error(`unexpected socket message ${message.type}`);
				}
			});
			const send = socket.send.bind(socket);
			socket.send = (data) => {
				assert(ws);
				const { id, op } = JSON.parse(String(data));
				commands.add(op);
				assert(!acks.has(id));
				send(data);
			};
			if (!ws) Object.defineProperty(socket, "readyState", { value: WebSocket.CONNECTING });
			return socket;
		},
	};
}

async function edits(mixer: Mixer, ws: boolean) {
	const show = await mixer.addScene("Interview", 0);
	const scene = show.collection.scenes[0];
	assert.equal(scene.name, "Interview");
	const id = scene.id;
	assert.equal((await mixer.patchScene(id, { name: "Live", index: 1 })).collection.scenes[1].name, "Live");
	const duplicate = (await mixer.duplicateScene(id)).collection.scenes[2];
	assert.equal(duplicate.name, "Live copy");
	await mixer.removeScene(duplicate.id);
	const transition = { kind: "slide", duration: "200ms", direction: "left" } as const;
	const resize = await mixer.patchShow({ width: 320, height: 180, framerate: 24, transition });
	assert.deepEqual(resize.collection.transition, transition);
	assert.deepEqual(resize.collection.canvas, { width: 320, height: 180, framerate: 24 });
	const name = "Title & label";
	const placed = await mixer.putSource(name, { kind: "text", text: "Hello", size: 24, color: "#ffffff" }, 41);
	assert.equal(placed.collection.sources[name].kind, "text");
	const item = {
		source: name,
		rect: RECT,
		index: 0,
		shape: {},
		visible: true,
		locked: false,
		crop: { left: 0, top: 0, right: 0, bottom: 0 },
		filters: [{ kind: "opacity", amount: 0.5 }],
	};
	const layer = await mixer.addItem(id, item, 41);
	assert.equal(mixer.show.peek()?.collection.scenes[1].items[0].id, layer);
	// Sharing the source's query gesture with placement makes this one undo.
	assert.equal((await mixer.undo()).collection.sources[name], undefined);
	assert.equal((await mixer.redo()).collection.scenes[1].items[0].id, layer);
	const top = await mixer.addItem("top", item);
	const patched = await mixer.patchItem(top, { ...item, visible: false, locked: true }, 42);
	assert.deepEqual(patched.collection.top[0], {
		...fixture.collection.top[0],
		source: name,
		id: top,
		visible: false,
		locked: true,
		filters: item.filters,
	});
	await mixer.removeItem(top);
	await mixer.removeItem(layer);
	await assert.rejects(mixer.removeSource(name, 0), (error) => {
		assert(error instanceof RequestError);
		assert.equal(error.status, 409);
		assert.equal(error.code, "conflict");
		assert.equal(error.sent, ws);
		assert.equal(error.message, "the show changed before this request was applied");
		return true;
	});
	await mixer.removeSource(name, mixer.show.peek()?.revision);
	await mixer.putSource("clip", { kind: "media", path: "clip.mp4", loop: true, restart: true });
	const audio = { heard: true, muted: false, gain: 0.5, pan: 0.25, delay: "80ms" };
	assert.deepEqual((await mixer.patchAudio("clip", audio, 43)).collection.audio.clip, audio);
	await mixer.patchAudio("clip", { delay: 50 });
	await mixer.hear("clip", false);
	if (!ws) {
		assert.equal((await mixer.offAir(id)).off_air_scene, id);
		assert.equal((await mixer.take(id)).program_scene, id);
		assert.equal((await mixer.cut(id)).program_scene, id);
		assert.equal((await mixer.panic()).program_scene, null);
		assert.equal((await mixer.frame("stage"))?.type, "image/jpeg");
		await mixer.frame({ scene: id });
		await mixer.frame({ source: "clip" });
		await assert.rejects(mixer.play("clip"), (error) => error instanceof RequestError);
		await mixer.stop("clip");
	}
	await mixer.removeScene(id);
}

async function controls(mixer: Mixer): Promise<{ preview: unknown; invite: unknown }> {
	const preview = await mixer.preview();
	assert.equal(preview.mode, "moq");
	assert(preview.token.length > 0);
	assert.deepEqual(preview, {
		mode: "moq",
		url: "/api/v1/moq",
		program: "program",
		off_air: "off-air",
		frame: "/api/v1/preview/frame",
		token: preview.token,
	});
	const invite = await mixer.invite("Contract");
	assert.equal(invite.name, "Contract");
	assert.equal(invite.generation, 0);
	assert(invite.expires > 0);
	assert.equal(parse(new URL(invite.link).hash.slice(1)).name, invite.name);
	const update = await ops.promise;
	assert.equal(mixer.show.peek()?.guests.Contract.invited, true);
	assert.equal(update.guests.Contract.generation, invite.generation);
	assert.deepEqual(update.destinations, []);
	assert.equal(update.recording, null);
	assert(update.ops_revision > 0);
	assert.equal((await mixer.revoke(invite.name)).guests.Contract.removed, true);
	const encode = { codec: "h264", lines: 720, framerate: 30, bitrate: 3000, keyframe: "2s", constant: true } as const;
	const added = await mixer.addDestination({
		kind: "rtmp",
		name: "Studio",
		url: "rtmps://example.com/live",
		stream_key: "key",
		enabled: false,
		audio: "opus",
		encode,
	});
	const [dest] = added.destinations;
	assert.equal(dest.kind, "rtmp");
	assert.equal(dest.enabled, false);
	assert.deepEqual(dest.encode, encode);
	assert.equal((await mixer.patchDestination(dest.id, { name: "Main" })).destinations[0].name, "Main");
	assert.deepEqual((await mixer.removeDestination(dest.id)).destinations, []);
	await mixer.goLive(true);
	await mixer.goLive(false);
	await mixer.record(true);
	await mixer.record(false);
	return { preview, invite };
}

let wire: { state: State; fake: typeof fixture.collection; preview?: unknown; invite?: unknown } | undefined;
for (const ws of [false, true]) {
	const mixer = new Mixer(target, transport(ws));
	try {
		while (mixer.status.peek() === "connecting") await mixer.status.changed();
		assert.equal(mixer.status.peek(), "connected", mixer.error.peek()?.message);
		const initial = mixer.show.peek();
		assert(initial);
		assert.deepEqual(Object.keys(initial).sort(), Object.keys(reduce(EMPTY, fixture).show ?? {}).sort());
		assert.equal(initial.off_air_scene, null);
		assert.equal(mixer.live.peek(), "off");
		await edits(mixer, ws);
		if (!ws) {
			const sample = await tick.promise;
			const model = reduce(EMPTY, sample);
			assert.equal(model.conditions.clip.kind, "media");
			assert.equal(typeof sample.sources.clip.status, "string");
			assert.equal(typeof sample.revision, "number");
			assert.equal(typeof sample.health.gpu_copies, "number");
			assert.equal(typeof sample.health.encoder_load, "number");
			assert.equal(sample.health.render_error, null);
			assert.equal(model.live, "off");
			assert.deepEqual(model.levels, sample.peak_audio_levels);
		} else {
			const samples = await controls(mixer);
			wire = { state: mixer.show.peek() as State, fake: fixture.collection, ...samples };
		}
	} finally {
		mixer.close();
	}
}
assert.deepEqual(
	commands,
	new Set([
		"create_scene",
		"patch_scene",
		"duplicate_scene",
		"delete_scene",
		"put_source",
		"delete_source",
		"add_item",
		"delete_item",
		"patch_item",
		"patch_show",
		"patch_audio",
		"undo",
		"redo",
	]),
);
if (!wire) throw new Error("the real mixer did not produce a wire sample");
process.stdout.write(JSON.stringify(wire));
