/**
 * A mixer in memory for tests: enough of the API to answer what the page
 * sends, and a record of every request it got.
 *
 * @module
 */

import { onTestFinished } from "bun:test";
import { race } from "@moq/signals";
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
		ops_revision: 0,
		collection: {
			canvas: { width: 1920, height: 1080, framerate: 30 },
			transition: { kind: "fade", duration: "300ms" },
			scenes: [
				{ id: 1, name: "A", items: [item(10, "clip")] },
				{ id: 2, name: "B", items: [] },
			],
			top: [item(20, "logo")],
			sources: {
				clip: { kind: "media", path: "clip.mp4" },
				logo: { kind: "image", path: "logo.png" },
				Grace: { kind: "broadcast", path: "guests/Grace/camera.hang" },
			},
			audio: { clip: { heard: true, gain: 1, muted: false } },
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
	};
}

export interface Call {
	method: string;
	path: string;
	body?: Record<string, unknown>;
}

export interface RpcCall {
	id: string;
	op: string;
	params: Record<string, unknown>;
}

export interface FakeOptions {
	/** Open the socket for commands instead of exercising HTTP fallback. */
	websocket?: boolean;
}

interface RpcError {
	code?: string;
	message?: string;
}

/** Rejects once `signal` aborts, as a browser's `fetch` does. */
function aborted(signal: AbortSignal | null | undefined): Promise<never> {
	return new Promise((_, reject) => {
		if (signal?.aborted) reject(signal.reason);
		signal?.addEventListener("abort", () => reject(signal.reason), { once: true });
	});
}

const json = (value: unknown) => new Response(JSON.stringify(value), { status: 200 });

export class Fake {
	state: State;
	readonly calls: Call[] = [];
	readonly rpc: RpcCall[] = [];
	readonly sockets: WebSocket[] = [];
	readonly headers: Headers[] = [];
	readonly protocols: string[][] = [];
	/** Answers instead of the mixer, when it returns something. */
	intercept: (call: Call) => Response | Promise<Response> | undefined = () => undefined;
	/** Whether an RPC command should be followed by the state message. */
	wsPush = true;
	/** Override the operational revision carried by the next RPC acknowledgement. */
	wsAckOpsRevision: number | undefined;
	/** Override the durable revision carried by the next RPC acknowledgement. */
	wsAckRevision: number | undefined;
	/** Reject the next RPC command with this safe error, without applying it. */
	wsError: RpcError | undefined;
	readonly websocket: boolean;
	#next = 100;

	constructor(initial: State = state(), options: FakeOptions = {}) {
		this.state = initial;
		this.websocket = options.websocket ?? false;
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

	pushOps(): void {
		const { guests, destinations, recording, ops_revision } = this.state;
		const data = JSON.stringify({ type: "ops", ops_revision, guests, destinations, recording });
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
			const answer = (async () => (await this.intercept(call)) ?? this.#answer(call))();
			return (await race([answer, aborted(init.signal)])) as Response;
		},
		socket: (url, protocols) => {
			this.protocols.push(protocols);
			const socket = {
				url: url.href,
				readyState: this.websocket ? 1 : 0,
				close: () => {},
				onmessage: null,
				send: (data: string) => this.#rpc(socket as unknown as WebSocket, JSON.parse(data) as RpcCall),
			} as unknown as WebSocket;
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
		if (method === "PATCH" && kind === "items") {
			const wanted = Number(id);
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

	#rpc(socket: WebSocket, request: RpcCall): void {
		this.rpc.push(request);
		if (this.wsError) {
			const error = this.wsError;
			this.wsError = undefined;
			socket.onmessage?.({
				data: JSON.stringify({ type: "ack", id: request.id, ok: false, error }),
			} as MessageEvent);
			return;
		}
		const call = this.#rpcCall(request);
		const response = this.#answer(call);
		const result = request.op === "add_item" ? { item_id: this.#next - 1 } : undefined;
		socket.onmessage?.({
			data: JSON.stringify({
				type: "ack",
				id: request.id,
				ok: true,
				revision: this.wsAckRevision ?? this.state.revision,
				ops_revision: this.wsAckOpsRevision ?? this.state.ops_revision,
				...(result ? { result } : {}),
			}),
		} as MessageEvent);
		void response;
		if (this.wsPush) queueMicrotask(() => this.push());
	}

	#rpcCall({ op, params }: RpcCall): Call {
		switch (op) {
			case "create_scene":
				return { method: "POST", path: "scenes", body: params };
			case "patch_scene":
				return { method: "PATCH", path: `scenes/${params.id}`, body: params.patch as Record<string, unknown> };
			case "delete_scene":
				return { method: "DELETE", path: `scenes/${params.id}` };
			case "add_item":
				return {
					method: "POST",
					path: params.top ? "top/items" : `scenes/${params.scene}/items`,
					body: params.item as Record<string, unknown>,
				};
			case "delete_item":
				return { method: "DELETE", path: `items/${params.id}` };
			case "patch_item":
				return { method: "PATCH", path: `items/${params.id}`, body: params.patch as Record<string, unknown> };
			case "put_source":
				return {
					method: "PUT",
					path: `sources/${params.name}`,
					body: params.source as Record<string, unknown>,
				};
			case "delete_source":
				return { method: "DELETE", path: `sources/${params.name}` };
			case "patch_audio":
				return { method: "PATCH", path: `audio/${params.name}`, body: params.patch as Record<string, unknown> };
			case "patch_show":
				return { method: "PATCH", path: "show", body: params };
			case "duplicate_scene":
				return { method: "POST", path: `scenes/${params.id}/duplicate`, body: params };
			case "undo":
			case "redo":
				return { method: "POST", path: op };
			default:
				throw new Error(`unknown fake RPC operation ${op}`);
		}
	}
}

/** A connected {@link Mixer} over `fake`, closed when the test ends. */
export async function connect(fake: Fake): Promise<Mixer> {
	const mixer = new Mixer({ url: new URL("https://mixer.example/studio/"), token: "secret" }, fake.transport);
	onTestFinished(() => mixer.close());
	while (mixer.status.peek() !== "connected") await mixer.status.changed();
	return mixer;
}
