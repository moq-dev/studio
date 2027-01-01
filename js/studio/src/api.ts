/**
 * The mixer's control API: commands over HTTP, and its state over a WebSocket
 * that reconnects for as long as the page is open.
 *
 * @module
 */

import { Duration, sleep } from "@moq/clock";
import { Effect, type Getter, Signal } from "@moq/signals";
import {
	type Audio,
	type Canvas,
	type Condition,
	type Crop,
	type Destination,
	EMPTY,
	type Encode,
	type Filter,
	type Health,
	type Item,
	type Live,
	type Message,
	type Model,
	type Place,
	type Rect,
	reduce,
	type Shape,
	type Show,
	SILENT,
	type Source,
	type State,
	type Transition,
} from "./producer/state.ts";

/** Which mixer to control, and the token it was started with. */
export interface Target {
	url: URL;
	token: string;
}

/** `unauthorized` waits for another token. Every other failure is retried. */
export type Status = "connecting" | "connected" | "disconnected" | "unauthorized";

/** A request the mixer refused, or never answered. */
export class RequestError extends Error {
	/** The HTTP status, or 0 without an answer. */
	readonly status: number;
	readonly code?: string;
	/** A WebSocket command was sent, so retrying it could apply it twice. */
	readonly sent: boolean;

	constructor(status: number, details?: { code?: string; message?: string }, options?: ErrorOptions, sent = false) {
		super(
			details?.message ??
				(status === 0
					? "the mixer did not answer"
					: status === 401
						? "the mixer refused this token"
						: status === 404
							? "it no longer exists"
							: "the mixer refused it"),
			options,
		);
		this.status = status;
		this.code = details?.code;
		this.sent = sent;
	}
}

interface WsAck {
	type: "ack";
	id: string;
	ok: boolean;
	revision?: number;
	ops_revision?: number;
	result?: unknown;
	error?: { code?: string; message?: string };
}

interface WsResult {
	result: unknown;
	revision?: number;
	opsRevision?: number;
}

export interface ItemInput {
	source: string;
	rect: Rect;
	index?: number;
	visible?: boolean;
	locked?: boolean;
	shape?: Shape;
	crop?: Crop;
	filters?: Filter[];
}

export type ItemPatch = Partial<ItemInput> & { index?: number };
export type AudioPatch = Partial<Omit<Audio, "delay">> & {
	/** Milliseconds, or a duration such as `80ms`. */
	delay?: number | string;
};

export interface DestinationPatch {
	kind?: Destination["kind"];
	name?: string;
	url?: string;
	stream_key?: string;
	enabled?: boolean;
	audio?: Destination["audio"];
	encode?: Partial<Encode>;
}

/** Where to play the program from. */
export type PreviewDescriptor =
	| { mode: "frame"; url: string }
	| { mode: "moq"; url: string; program: string; off_air: string; frame: string; token: string };

export interface Invite {
	name: string;
	generation: number;
	/** Private to the guest it names. */
	link: string;
	/** Unix seconds. */
	expires: number;
}

/** What a browser gives a {@link Mixer}, replaced in tests. */
export interface Transport {
	fetch: (url: URL, init: RequestInit) => Promise<Response>;
	socket: (url: URL, protocols: string[]) => WebSocket;
}

const BROWSER: Transport = {
	fetch: (url, init) => fetch(url, init),
	socket: (url, protocols) => new WebSocket(url, protocols),
};

/** Longer than any command takes, so a dead connection fails rather than hangs. */
const REQUEST_TIMEOUT = 10_000;
/** The mixer ticks every 60 ms, so this much silence is a dead connection. */
const SILENCE = 5000;
// @moq/net's own reconnect pacing.
const RETRY_INITIAL = 200;
const RETRY_MAX = 5000;
/** The least time between two steps of one drag: 25 a second is smooth, and spares the mixer. */
const PACE = 40;

/** Identifies one drag or one pull of a slider, which undoes as a whole. */
export function gesture(): number {
	const [high, low] = crypto.getRandomValues(new Uint32Array(2));
	return (high & 0x1fffff) * 2 ** 32 + low;
}

const closedError = () => new RequestError(0, { message: "this page let go of the mixer" });

interface Edit {
	/** The part of the show it changes, which later steps of the same gesture replace. */
	key?: string;
	gesture?: number;
	body?: Record<string, unknown>;
	send: (body: Record<string, unknown> | undefined) => Promise<unknown>;
	done: PromiseWithResolvers<unknown>;
}

/**
 * One mixer. Edits go out one at a time, in order, so an undo never overtakes
 * what it undoes, and the steps of a drag that pile up behind a slow
 * connection merge into the newest. What is on air is never kept waiting:
 * Panic, Take, Cut, and the outputs skip the line.
 */
export class Mixer {
	readonly target: Target;

	#status = new Signal<Status>("connecting");
	readonly status: Getter<Status> = this.#status;
	#error = new Signal<Error | undefined>(undefined);
	/** Why it is not connected. */
	readonly error: Getter<Error | undefined> = this.#error;

	/** The show, with edits not yet confirmed already applied. */
	#show = new Signal<Show | undefined>(undefined);
	readonly show: Getter<Show | undefined> = this.#show;
	#conditions = new Signal<Record<string, Condition>>({});
	readonly conditions: Getter<Record<string, Condition>> = this.#conditions;
	#levels = new Signal<Record<string, number>>({});
	readonly levels: Getter<Record<string, number>> = this.#levels;
	#health = new Signal<Health | undefined>(undefined);
	readonly health: Getter<Health | undefined> = this.#health;
	#live = new Signal<Live>("off");
	readonly live: Getter<Live> = this.#live;

	#model: Model = EMPTY;
	/** Counts connections, since a restarted mixer counts revisions from zero again. */
	#epoch = 0;
	#socket: WebSocket | undefined;
	#nextRequest = 0;
	#pending = new Map<
		string,
		{
			resolve: (value: WsResult) => void;
			reject: (error: unknown) => void;
			timer: ReturnType<typeof setTimeout>;
			acked?: boolean;
			result?: unknown;
			revision?: number;
			opsRevision?: number;
		}
	>();
	/** The edit the mixer has yet to answer, shown until it does. */
	#sent: Edit | undefined;
	#queue: Edit[] = [];
	#sending = false;
	#transport: Transport;
	#signals = new Effect();
	#closed = this.#signals.abort;

	constructor(target: Target, transport: Transport = BROWSER) {
		this.target = target;
		this.#transport = transport;
		this.#signals.spawn(() => this.#connect());
	}

	/** Stop for good: nothing still waiting is sent, and every unanswered request fails. */
	close(): void {
		const dropped = this.#queue.splice(0);
		this.#signals.close();
		for (const edit of dropped) edit.done.reject(closedError());
	}

	#url(path: string): URL {
		const base = new URL(this.target.url);
		if (!base.pathname.endsWith("/")) base.pathname += "/";
		return new URL(`api/v1/${path}`, base);
	}

	async #request(method: string, path: string, body?: unknown): Promise<Response> {
		if (this.#closed.aborted) throw closedError();
		const headers: Record<string, string> = { Authorization: `Bearer ${this.target.token}` };
		if (body !== undefined) headers["Content-Type"] = "application/json";
		let response: Response;
		try {
			response = await this.#transport.fetch(this.#url(path), {
				method,
				headers,
				body: body === undefined ? undefined : JSON.stringify(body),
				cache: "no-store",
				signal: AbortSignal.any([this.#closed, AbortSignal.timeout(REQUEST_TIMEOUT)]),
			});
		} catch (error) {
			throw new RequestError(0, undefined, { cause: error });
		}
		if (!response.ok) {
			let details: { code?: string; message?: string } | undefined;
			try {
				const body = (await response.clone().json()) as {
					error?: { code?: unknown; message?: unknown };
				};
				if (body.error && typeof body.error === "object") {
					details = {
						code: typeof body.error.code === "string" ? body.error.code : undefined,
						message: typeof body.error.message === "string" ? body.error.message : undefined,
					};
				}
			} catch {
				// The status fallback below is deliberately stable for non-JSON errors.
			}
			throw new RequestError(response.status, details);
		}
		return response;
	}

	/** Send a command that answers with the state after it. */
	async #command(method: string, path: string, body?: unknown): Promise<State> {
		const epoch = this.#epoch;
		const response = await this.#request(method, path, body);
		const state = (await response.json()) as State;
		if (epoch === this.#epoch) this.#receive(state);
		return state;
	}

	/** The newest show the mixer reported, without edits it has yet to confirm. */
	#latest(): Show | Promise<Show> {
		return this.#model.show ?? this.#command("GET", "state");
	}

	// ---- State ----

	async #connect(): Promise<void> {
		const closed = this.#closed;
		let delay = RETRY_INITIAL;
		while (!closed.aborted) {
			try {
				// A WebSocket hides why it failed, so ask over HTTP first.
				await this.#request("GET", "state");
				if (closed.aborted) return;
				await this.#listen(() => {
					delay = RETRY_INITIAL;
				});
			} catch (error) {
				if (closed.aborted) return;
				const failure = error instanceof Error ? error : new Error(String(error));
				this.#error.set(failure);
				if (failure instanceof RequestError && failure.status === 401) {
					this.#status.set("unauthorized");
					return;
				}
			}
			if (closed.aborted) return;
			this.#status.set("disconnected");
			await sleep(Duration.millis(delay), { signal: closed }).catch(() => undefined);
			delay = Math.min(delay * 2, RETRY_MAX);
		}
	}

	/** Follow one WebSocket until it closes. */
	#listen(connected: () => void): Promise<void> {
		const url = this.#url("ws");
		url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
		// Browsers forbid duplicate subprotocols. The scheme is case-insensitive.
		const { token } = this.target;
		const protocols = [token === "bearer" ? "Bearer" : "bearer", token];

		return new Promise<void>((resolve, reject) => {
			const closed = this.#closed;
			const socket = this.#transport.socket(url, protocols);
			let silence: ReturnType<typeof setTimeout>;
			const finish = (error?: Error) => {
				clearTimeout(silence);
				closed.removeEventListener("abort", stop);
				socket.onmessage = socket.onclose = socket.onerror = null;
				socket.close();
				if (this.#socket === socket) this.#socket = undefined;
				for (const pending of this.#pending.values()) {
					clearTimeout(pending.timer);
					pending.reject(error ?? new RequestError(0, undefined, undefined, true));
				}
				this.#pending.clear();
				if (error) reject(error);
				else resolve();
			};
			const stop = () => finish();
			const listen = () => {
				clearTimeout(silence);
				silence = setTimeout(() => finish(new Error("the mixer went quiet")), SILENCE);
			};
			closed.addEventListener("abort", stop, { once: true });
			listen();
			let first = true;
			socket.onmessage = (event: MessageEvent<string>) => {
				listen();
				let message: Message | WsAck;
				try {
					message = JSON.parse(event.data) as Message | WsAck;
				} catch {
					finish(new Error("the mixer sent invalid WebSocket JSON"));
					return;
				}
				if (message.type === "ack") {
					const pending = this.#pending.get(message.id);
					if (!pending) return;
					if (!message.ok) {
						this.#pending.delete(message.id);
						clearTimeout(pending.timer);
						const status =
							message.error?.code === "not_found" ? 404 : message.error?.code === "conflict" ? 409 : 400;
						pending.reject(new RequestError(status, message.error, undefined, true));
						return;
					}
					pending.acked = true;
					pending.result = message.result;
					pending.revision = message.revision;
					pending.opsRevision = message.ops_revision;
					this.#settleAcks();
					return;
				}
				if (first) {
					// Whatever ran before this connection may have been another process.
					first = false;
					this.#epoch++;
					this.#model = EMPTY;
				}
				this.#receive(message);
				this.#settleAcks();
				if (this.#status.peek() !== "connected") {
					connected();
					this.#error.set(undefined);
					this.#status.set("connected");
				}
			};
			this.#socket = socket;
			socket.onclose = () => finish(new Error("the mixer closed the connection"));
			socket.onerror = () => finish(new Error("the connection to the mixer failed"));
		});
	}

	#settleAcks(): void {
		const revision = this.#model.show?.revision;
		const opsRevision = this.#model.show?.ops_revision;
		for (const [id, pending] of this.#pending) {
			if (!pending.acked) continue;
			if (pending.revision !== undefined && (revision === undefined || revision < pending.revision)) continue;
			if (pending.opsRevision !== undefined && (opsRevision === undefined || opsRevision < pending.opsRevision))
				continue;
			this.#pending.delete(id);
			clearTimeout(pending.timer);
			pending.resolve({
				result: pending.result,
				revision: pending.revision,
				opsRevision: pending.opsRevision,
			});
		}
	}

	/** Send a compact command over the authenticated socket when it is open. */
	#ws(op: string, params: Record<string, unknown>): Promise<WsResult> | undefined {
		const socket = this.#socket;
		if (!socket || socket.readyState !== WebSocket.OPEN) return undefined;
		const id = `${this.#epoch}-${this.#nextRequest++}`;
		return new Promise<WsResult>((resolve, reject) => {
			const timer = setTimeout(() => {
				this.#pending.delete(id);
				reject(new RequestError(0, undefined, undefined, true));
			}, REQUEST_TIMEOUT);
			this.#pending.set(id, { resolve, reject, timer });
			try {
				socket.send(JSON.stringify({ type: "cmd", id, op, params }));
			} catch (error) {
				clearTimeout(timer);
				this.#pending.delete(id);
				reject(new RequestError(0, undefined, { cause: error }));
			}
		});
	}

	#receive(message: Message | State): void {
		const model = reduce(this.#model, message);
		if (model === this.#model) return;
		this.#model = model;
		this.#publish();
	}

	#publish(): void {
		const { show, conditions, levels, health, live } = this.#model;
		this.#show.set(show && this.#overlay(show));
		this.#conditions.set(conditions);
		this.#levels.set(levels);
		this.#health.set(health);
		this.#live.set(live);
	}

	/** `show` with every unanswered edit replayed over it in order, so a refused one takes only itself back. */
	#overlay(show: Show): Show {
		const patches = new Map<string, Record<string, unknown>>();
		for (const edit of this.#sent ? [this.#sent, ...this.#queue] : this.#queue) {
			if (!edit.key || !edit.body) continue;
			// The order of a list is not a field of the item, so it waits for the mixer.
			const { index: _, ...fields } = edit.body;
			if (typeof fields.delay === "number") fields.delay = `${fields.delay}ms`;
			patches.set(edit.key, { ...patches.get(edit.key), ...fields });
		}
		if (patches.size === 0) return show;
		const patched = (item: Item): Item => {
			const patch = patches.get(`item:${item.id}`);
			return patch ? { ...item, ...patch } : item;
		};
		const { collection } = show;
		const audio = { ...collection.audio };
		for (const [key, patch] of patches) {
			if (!key.startsWith("audio:")) continue;
			const name = key.slice("audio:".length);
			audio[name] = { ...SILENT, ...audio[name], ...patch };
		}
		return {
			...show,
			collection: {
				...collection,
				audio,
				top: collection.top.map(patched),
				scenes: collection.scenes.map((scene) => ({ ...scene, items: scene.items.map(patched) })),
			},
		};
	}

	// ---- Edits ----

	/** Queue an edit, merging it into the newest one waiting if that is an earlier step of the same gesture. */
	#edit<T>(edit: Pick<Edit, "key" | "gesture" | "body"> & { send: Edit["send"] }): Promise<T> {
		if (this.#closed.aborted) return Promise.reject(closedError());
		const { key, body } = edit;
		const last = this.#queue.at(-1);
		if (last && key && edit.gesture !== undefined && last.key === key && last.gesture === edit.gesture) {
			last.body = { ...last.body, ...body };
			this.#publish();
			return last.done.promise as Promise<T>;
		}
		const queued: Edit = { ...edit, done: Promise.withResolvers() };
		this.#queue.push(queued);
		if (key) this.#publish();
		void this.#drain();
		return queued.done.promise as Promise<T>;
	}

	async #drain(): Promise<void> {
		if (this.#sending) return;
		this.#sending = true;
		try {
			for (let edit = this.#queue.shift(); edit; edit = this.#queue.shift()) {
				this.#sent = edit;
				const { key, gesture } = edit;
				const pace =
					gesture === undefined ? undefined : new Promise<void>((resolve) => setTimeout(resolve, PACE));
				const body = gesture === undefined ? edit.body : { ...edit.body, gesture };
				let outcome: { value: unknown } | { error: unknown };
				try {
					outcome = { value: await edit.send(body) };
				} catch (error) {
					outcome = { error };
				}
				this.#sent = undefined;
				if (key) this.#publish();
				if ("error" in outcome) edit.done.reject(outcome.error);
				else edit.done.resolve(outcome.value);
				await pace;
			}
		} finally {
			this.#sending = false;
		}
	}

	async #wsFallback<T>(
		command: { op: string; params: Record<string, unknown> } | undefined,
		fallback: () => Promise<T>,
		map: (ack: WsResult) => T | Promise<T>,
	): Promise<T> {
		if (command) {
			const rpc = this.#ws(command.op, command.params);
			if (rpc !== undefined) {
				try {
					return await map(await rpc);
				} catch (error) {
					if (!(error instanceof RequestError) || error.status !== 0 || error.sent) throw error;
				}
			}
		}
		return fallback();
	}

	#queued(
		method: string,
		path: string,
		body?: Record<string, unknown>,
		command?: (body: Record<string, unknown>) => { op: string; params: Record<string, unknown> },
		map: (ack: WsResult) => Show | Promise<Show> = () => this.#latest(),
	): Promise<Show> {
		return this.#edit({
			body,
			send: (body) => this.#wsFallback(command?.(body ?? {}), () => this.#command(method, path, body), map),
		});
	}

	/** Change a layer, showing it at once. Steps sharing a gesture undo together. */
	patchItem(id: number, patch: ItemPatch, gesture?: number): Promise<Show> {
		const path = `items/${id}`;
		return this.#edit({
			key: `item:${id}`,
			gesture,
			body: { ...patch },
			send: (body) =>
				this.#wsFallback(
					{ op: "patch_item", params: { id, patch: body ?? {} } },
					() => this.#command("PATCH", path, body),
					() => this.#latest(),
				),
		});
	}

	/** Add a layer in front of the rest of `place`, returning its identity. */
	addItem(place: Place, item: ItemInput, editGesture?: number): Promise<number> {
		const path = place === "top" ? "top/items" : `scenes/${place}/items`;
		const body = editGesture === undefined ? { ...item } : { ...item, gesture: editGesture };
		return this.#edit({
			body,
			send: (body) =>
				this.#wsFallback(
					place === "top"
						? { op: "add_item", params: { top: true, item: body ?? {} } }
						: { op: "add_item", params: { scene: place, item: body ?? {} } },
					async () => {
						const epoch = this.#epoch;
						const response = await this.#request("POST", path, body);
						const added = (await response.json()) as { item_id: number; state: State };
						if (epoch === this.#epoch) this.#receive(added.state);
						return added.item_id;
					},
					({ result }) => {
						const itemId = (result as { item_id?: unknown } | undefined)?.item_id;
						if (typeof itemId !== "number") throw new RequestError(400);
						return itemId;
					},
				),
		});
	}

	removeItem(id: number): Promise<Show> {
		return this.#queued("DELETE", `items/${id}`, undefined, () => ({ op: "delete_item", params: { id } }));
	}

	putSource(name: string, source: Source, editGesture?: number): Promise<Show> {
		const path = `sources/${encodeURIComponent(name)}${editGesture === undefined ? "" : `?gesture=${editGesture}`}`;
		return this.#queued(
			"PUT",
			path,
			{ ...source },
			(body) => ({
				op: "put_source",
				params: {
					name,
					source: body,
					...(editGesture === undefined ? {} : { gesture: editGesture }),
				},
			}),
			async (ack) => {
				const current = await this.#latest();
				return ack.revision === undefined ? current : { ...current, revision: ack.revision };
			},
		);
	}

	removeSource(name: string, expectedRevision?: number): Promise<Show> {
		const query = expectedRevision === undefined ? "" : `?expected_revision=${expectedRevision}`;
		return this.#queued("DELETE", `sources/${encodeURIComponent(name)}${query}`, undefined, () => ({
			op: "delete_source",
			params: { name, ...(expectedRevision === undefined ? {} : { expected_revision: expectedRevision }) },
		}));
	}

	/** Change how a source sounds, showing it at once. */
	patchAudio(name: string, patch: AudioPatch, gesture?: number): Promise<Show> {
		return this.#edit({
			key: `audio:${name}`,
			gesture,
			body: { ...patch },
			send: (body) =>
				this.#wsFallback(
					{ op: "patch_audio", params: { name, patch: body ?? {} } },
					() => this.#command("PATCH", `audio/${encodeURIComponent(name)}`, body),
					() => this.#latest(),
				),
		});
	}

	/** Bring a source into the mix, or silence it so that no later Take or Cut brings it back. */
	hear(name: string, on: boolean): Promise<Show> {
		return this.patchAudio(name, { heard: on, muted: !on });
	}

	addScene(name: string, index?: number): Promise<Show> {
		return this.#queued("POST", "scenes", { name, index }, (body) => ({ op: "create_scene", params: body }));
	}

	patchScene(id: number, patch: { name?: string; index?: number }): Promise<Show> {
		return this.#queued("PATCH", `scenes/${id}`, patch, (body) => ({
			op: "patch_scene",
			params: { id, patch: body },
		}));
	}

	removeScene(id: number): Promise<Show> {
		return this.#queued("DELETE", `scenes/${id}`, undefined, () => ({ op: "delete_scene", params: { id } }));
	}

	duplicateScene(id: number): Promise<Show> {
		return this.#queued("POST", `scenes/${id}/duplicate`, {}, (body) => ({
			op: "duplicate_scene",
			params: { id, ...body },
		}));
	}

	patchShow(patch: Partial<Canvas> & { transition?: Transition }): Promise<Show> {
		return this.#queued("PATCH", "show", patch, (body) => ({ op: "patch_show", params: body }));
	}

	undo(): Promise<Show> {
		return this.#queued("POST", "undo", undefined, () => ({ op: "undo", params: {} }));
	}

	redo(): Promise<Show> {
		return this.#queued("POST", "redo", undefined, () => ({ op: "redo", params: {} }));
	}

	// ---- On air ----

	/**
	 * Mute every input, hide the top layers, and cut to blank, in one request.
	 * Edits still waiting are dropped, or one could put a voice back on air.
	 */
	panic(): Promise<Show> {
		const dropped = this.#queue.splice(0);
		this.#sent = undefined;
		this.#publish();
		for (const edit of dropped) edit.done.reject(new Error("Panic came first"));
		return this.#command("POST", "panic");
	}

	/** Bring a scene to program by the show's transition. */
	take(id: number): Promise<Show> {
		return this.#command("POST", `scenes/${id}/take`);
	}

	cut(id: number): Promise<Show> {
		return this.#command("POST", `scenes/${id}/cut`);
	}

	/** Open a scene off air. The one on program closes the off-air stage. */
	offAir(id: number): Promise<Show> {
		return this.#command("POST", `scenes/${id}/off-air`);
	}

	play(name: string): Promise<Show> {
		return this.#command("POST", `sources/${encodeURIComponent(name)}/play`);
	}

	stop(name: string): Promise<Show> {
		return this.#command("POST", `sources/${encodeURIComponent(name)}/stop`);
	}

	goLive(on: boolean): Promise<Show> {
		return this.#command("POST", on ? "live/start" : "live/stop");
	}

	record(on: boolean): Promise<Show> {
		return this.#command("POST", on ? "recording/start" : "recording/stop");
	}

	addDestination(destination: DestinationPatch): Promise<Show> {
		return this.#command("POST", "destinations", destination);
	}

	patchDestination(id: string, patch: DestinationPatch): Promise<Show> {
		return this.#command("PATCH", `destinations/${encodeURIComponent(id)}`, patch);
	}

	removeDestination(id: string): Promise<Show> {
		return this.#command("DELETE", `destinations/${encodeURIComponent(id)}`);
	}

	// ---- Guests and pictures ----

	async invite(name: string): Promise<Invite> {
		const response = await this.#request("POST", "guests/invite", { name });
		return (await response.json()) as Invite;
	}

	/** Take a guest off every layer and stop renewing their token. */
	revoke(name: string): Promise<Show> {
		return this.#command("DELETE", `guests/${encodeURIComponent(name)}`);
	}

	async preview(): Promise<PreviewDescriptor> {
		const response = await this.#request("GET", "preview");
		return (await response.json()) as PreviewDescriptor;
	}

	/** One JPEG of the stage, a scene, or a source, or `undefined` while there is no picture. */
	async frame(of: "stage" | { scene: number } | { source: string }): Promise<Blob | undefined> {
		const path =
			of === "stage"
				? "preview/frame"
				: "scene" in of
					? `scenes/${of.scene}/frame`
					: `sources/${encodeURIComponent(of.source)}/frame`;
		const response = await this.#request("GET", path);
		return response.status === 204 ? undefined : response.blob();
	}
}
