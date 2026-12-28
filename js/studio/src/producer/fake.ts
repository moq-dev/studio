/**
 * A mixer in memory for tests: enough of the API to answer what the page
 * sends, and a record of every request it got.
 *
 * @module
 */

import { onTestFinished } from "bun:test";
import { Mixer, type Transport } from "../api.ts";
import { type Collection, type Item, SILENT, type State } from "./state.ts";

export const RECT = { x: 0, y: 0, width: 640, height: 360 };

export function item(id: number, source: string, extra: Partial<Item> = {}): Item {
	return {
		id,
		source,
		rect: RECT,
		visible: true,
		locked: false,
		shape: {},
		crop: { left: 0, top: 0, right: 0, bottom: 0 },
		filters: [],
		...extra,
	};
}

/** A show with a clip on program, a guest's camera placed nowhere, and a logo over every scene. */
export function state(collection: Partial<Collection> = {}): State {
	return {
		revision: 0,
		collection: {
			canvas: { width: 1920, height: 1080, framerate: 30 },
			transition: { kind: "fade", duration: "300ms" },
			scenes: [
				{ id: 1, name: "A", items: [item(10, "clip")] },
				{ id: 2, name: "B", items: [] },
			],
			top: [item(20, "logo")],
			sources: {
				clip: { kind: "media", path: "/clip.mp4" },
				logo: { kind: "image", path: "/logo.png" },
				Grace: { kind: "broadcast", path: "guests/Grace/camera.hang" },
			},
			audio: { clip: { heard: true, gain: 1, muted: false } },
			video: {},
			...collection,
		},
		program_scene: 1,
		off_air_scene: null,
		undo: null,
		redo: null,
		guests: {
			Grace: { generation: 0, invited: true, camera: true, screen: false, removed: false, renewal: "active" },
		},
		destinations: [],
		recording: null,
		sources: {
			Grace: { kind: "broadcast", status: "live", heard: false, muted: false, peak: 0, width: 1280, height: 720 },
		},
		peak_audio_levels: {},
		live: "off",
		health: { frame_time_us: 900, gpu_copies: 0, encoder_load: 0, render_error: null },
	} as unknown as State;
}

export interface Call {
	method: string;
	path: string;
	body?: Record<string, unknown>;
}

const json = (value: unknown) => new Response(JSON.stringify(value), { status: 200 });

export class Fake {
	state: State;
	readonly calls: Call[] = [];
	readonly sockets: WebSocket[] = [];
	readonly headers: Headers[] = [];
	readonly protocols: string[][] = [];
	/** Answers instead of the mixer, when it returns something. */
	intercept: (call: Call) => Response | Promise<Response> | undefined = () => undefined;
	#next = 100;

	constructor(initial: State = state()) {
		this.state = initial;
	}

	/** Every request that changes the show. */
	get commands(): Call[] {
		return this.calls.filter(({ method }) => method !== "GET");
	}

	/** Tell every open socket, as the mixer does after each revision. */
	push(): void {
		const data = JSON.stringify({ type: "state", ...this.state });
		for (const socket of this.sockets) socket.onmessage?.({ data } as MessageEvent);
	}

	readonly transport: Transport = {
		fetch: async (url, init) => {
			const path = url.pathname.replace(/^.*\/api\/v1\//, "");
			const call: Call = {
				method: init.method ?? "GET",
				path: decodeURIComponent(path),
				...(init.body ? { body: JSON.parse(String(init.body)) } : {}),
			};
			this.calls.push(call);
			this.headers.push(new Headers(init.headers));
			return (await this.intercept(call)) ?? this.#answer(call);
		},
		socket: (_, protocols) => {
			this.protocols.push(protocols);
			const socket = { close: () => {}, onmessage: null } as unknown as WebSocket;
			this.sockets.push(socket);
			queueMicrotask(() => this.push());
			return socket;
		},
	};

	#edit(change: (collection: Collection) => void): void {
		const collection = structuredClone(this.state.collection);
		change(collection);
		this.state = { ...this.state, revision: this.state.revision + 1, collection };
	}

	#answer({ method, path, body = {} }: Call): Response {
		const { gesture: _, index: __, ...patch } = body;
		const [kind, id, action] = path.split("/");
		if (method === "GET") return path.endsWith("frame") ? new Response("jpeg") : json(this.state);
		if (method === "PATCH" && (kind === "items" || kind === "top")) {
			const wanted = Number(path.split("/").at(-1));
			this.#edit((it) => {
				for (const item of [...it.top, ...it.scenes.flatMap((scene) => scene.items)]) {
					if (item.id === wanted) Object.assign(item, patch);
				}
			});
		} else if (method === "PATCH" && kind === "audio") {
			this.#edit((it) => {
				it.audio[id] = { ...SILENT, ...it.audio[id], ...patch };
			});
		} else if (method === "PUT" && kind === "sources") {
			this.#edit((it) => {
				it.sources[id] = body as never;
			});
		} else if (method === "POST" && path.endsWith("/items")) {
			const added = item(this.#next++, String(body.source), body);
			this.#edit((it) => {
				if (kind === "top") it.top.push(added);
				else it.scenes.find((scene) => scene.id === Number(id))?.items.push(added);
			});
			return json({ item_id: added.id, state: this.state });
		} else if (action === "take" || action === "cut") {
			this.#edit((it) => {
				const scene = it.scenes.find((scene) => scene.id === Number(id));
				// What the mixer does: what is on air is heard, unless the producer silenced it.
				for (const { source } of scene?.items ?? [])
					it.audio[source] = { ...SILENT, ...it.audio[source], heard: true };
			});
			this.state = { ...this.state, program_scene: Number(id), off_air_scene: null };
		} else if (path === "panic") {
			this.#edit(() => {});
			this.state = { ...this.state, program_scene: null, off_air_scene: null };
		} else this.#edit(() => {});
		return json(this.state);
	}
}

/** A connected {@link Mixer} over `fake`, closed when the test ends. */
export async function connect(fake: Fake): Promise<Mixer> {
	const mixer = new Mixer({ url: new URL("https://mixer.example/studio/"), token: "secret" }, fake.transport);
	onTestFinished(() => mixer.close());
	while (mixer.status.peek() !== "connected") await mixer.status.changed();
	return mixer;
}
