/**
 * The mixer's control API: commands over HTTP, and its state over a WebSocket
 * that reconnects for as long as the page is open.
 *
 * @module
 */

import { Duration } from "@moq/clock";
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

	constructor(status: number, options?: ErrorOptions) {
		super(
			status === 0
				? "the mixer did not answer"
				: status === 401
					? "the mixer refused this token"
					: status === 404
						? "it no longer exists"
						: "the mixer refused it",
			options,
		);
		this.status = status;
	}
}

export interface ItemInput {
	source: string;
	rect: Rect;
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
	| { mode: "moq"; url: string; broadcast?: string; token: string };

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

/** What an HTTP token may hold, and so what a WebSocket subprotocol can carry. */
const TOKEN = /^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/;

/** Identifies one drag or one pull of a slider, which undoes as a whole. */
export function gesture(): number {
	const [high, low] = crypto.getRandomValues(new Uint32Array(2));
	return (high & 0x1fffff) * 2 ** 32 + low;
}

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
	#optimistic = new Map<string, Record<string, unknown>>();
	#queue: Edit[] = [];
	#sending = false;
	#transport: Transport;
	#signals = new Effect();

	constructor(target: Target, transport: Transport = BROWSER) {
		this.target = target;
		this.#transport = transport;
		this.#signals.spawn(() => this.#connect());
	}

	close(): void {
		this.#signals.close();
	}

	#url(path: string): URL {
		const base = new URL(this.target.url);
		if (!base.pathname.endsWith("/")) base.pathname += "/";
		return new URL(`api/v1/${path}`, base);
	}

	async #request(method: string, path: string, body?: unknown): Promise<Response> {
		const headers: Record<string, string> = { Authorization: `Bearer ${this.target.token}` };
		if (body !== undefined) headers["Content-Type"] = "application/json";
		let response: Response;
		try {
			response = await this.#transport.fetch(this.#url(path), {
				method,
				headers,
				body: body === undefined ? undefined : JSON.stringify(body),
				cache: "no-store",
				signal: AbortSignal.timeout(REQUEST_TIMEOUT),
			});
		} catch (error) {
			throw new RequestError(0, { cause: error });
		}
		if (!response.ok) throw new RequestError(response.status);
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

	// ---- State ----

	async #connect(): Promise<void> {
		const closed = this.#signals.abort;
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
			await new Promise<void>((resolve) => {
				this.#signals.timer(resolve, Duration.millis(delay));
				closed.addEventListener("abort", () => resolve(), { once: true });
			});
			delay = Math.min(delay * 2, RETRY_MAX);
		}
	}

	/** Follow one WebSocket until it closes. */
	#listen(connected: () => void): Promise<void> {
		const url = this.#url("ws");
		url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
		let protocols: string[] = [];
		// A subprotocol keeps the token out of access logs, but cannot spell every token.
		if (TOKEN.test(this.target.token)) protocols = ["bearer", this.target.token];
		else url.searchParams.set("token", this.target.token);

		return new Promise((resolve, reject) => {
			const closed = this.#signals.abort;
			const socket = this.#transport.socket(url, protocols);
			let silence: ReturnType<typeof setTimeout>;
			const finish = (error?: Error) => {
				clearTimeout(silence);
				closed.removeEventListener("abort", stop);
				socket.onmessage = socket.onclose = socket.onerror = null;
				socket.close();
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
				const message = JSON.parse(event.data) as Message;
				if (first) {
					// Whatever ran before this connection may have been another process.
					first = false;
					this.#epoch++;
					this.#model = EMPTY;
				}
				this.#receive(message);
				if (this.#status.peek() !== "connected") {
					connected();
					this.#error.set(undefined);
					this.#status.set("connected");
				}
			};
			socket.onclose = () => finish(new Error("the mixer closed the connection"));
			socket.onerror = () => finish(new Error("the connection to the mixer failed"));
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

	#overlay(show: Show): Show {
		if (this.#optimistic.size === 0) return show;
		const patched = (item: Item): Item => {
			const patch = this.#optimistic.get(`item:${item.id}`);
			return patch ? { ...item, ...patch } : item;
		};
		const { collection } = show;
		const audio = { ...collection.audio };
		for (const [key, patch] of this.#optimistic) {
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
		const { key, body } = edit;
		if (key && body) {
			// The order of a list is not a field of the item, so it waits for the mixer.
			const { index: _, ...fields } = body;
			this.#optimistic.set(key, { ...this.#optimistic.get(key), ...fields });
			this.#publish();
		}
		const last = this.#queue.at(-1);
		if (last && key && edit.gesture !== undefined && last.key === key && last.gesture === edit.gesture) {
			last.body = { ...last.body, ...body };
			return last.done.promise as Promise<T>;
		}
		const queued: Edit = { ...edit, done: Promise.withResolvers() };
		this.#queue.push(queued);
		void this.#drain();
		return queued.done.promise as Promise<T>;
	}

	async #drain(): Promise<void> {
		if (this.#sending) return;
		this.#sending = true;
		try {
			for (let edit = this.#queue.shift(); edit; edit = this.#queue.shift()) {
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
				if (key && !this.#queue.some((waiting) => waiting.key === key)) {
					this.#optimistic.delete(key);
					this.#publish();
				}
				if ("error" in outcome) edit.done.reject(outcome.error);
				else edit.done.resolve(outcome.value);
				await pace;
			}
		} finally {
			this.#sending = false;
		}
	}

	#queued(method: string, path: string, body?: Record<string, unknown>): Promise<State> {
		return this.#edit({ body, send: (body) => this.#command(method, path, body) });
	}

	/** Change a layer, showing it at once. Steps sharing a gesture undo together. */
	patchItem(place: Place, id: number, patch: ItemPatch, gesture?: number): Promise<State> {
		const path = place === "top" ? `top/items/${id}` : `items/${id}`;
		return this.#edit({
			key: `item:${id}`,
			gesture,
			body: { ...patch },
			send: (body) => this.#command("PATCH", path, body),
		});
	}

	/** Add a layer in front of the rest of `place`, returning its identity. */
	addItem(place: Place, item: ItemInput): Promise<number> {
		const path = place === "top" ? "top/items" : `scenes/${place}/items`;
		return this.#edit({
			body: { ...item },
			send: async (body) => {
				const epoch = this.#epoch;
				const response = await this.#request("POST", path, body);
				const added = (await response.json()) as { item_id: number; state: State };
				if (epoch === this.#epoch) this.#receive(added.state);
				return added.item_id;
			},
		});
	}

	removeItem(place: Place, id: number): Promise<State> {
		return this.#queued("DELETE", place === "top" ? `top/items/${id}` : `items/${id}`);
	}

	putSource(name: string, source: Source): Promise<State> {
		return this.#queued("PUT", `sources/${encodeURIComponent(name)}`, { ...source });
	}

	removeSource(name: string): Promise<State> {
		return this.#queued("DELETE", `sources/${encodeURIComponent(name)}`);
	}

	/** Change how a source sounds, showing it at once. */
	patchAudio(name: string, patch: AudioPatch, gesture?: number): Promise<State> {
		return this.#edit({
			key: `audio:${name}`,
			gesture,
			body: { ...patch },
			send: (body) => this.#command("PATCH", `audio/${encodeURIComponent(name)}`, body),
		});
	}

	/** Bring a source into the mix, or silence it so that no later Take or Cut brings it back. */
	hear(name: string, on: boolean): Promise<State> {
		return this.patchAudio(name, { heard: on, muted: !on });
	}

	addScene(name: string, index?: number): Promise<State> {
		return this.#queued("POST", "scenes", { name, index });
	}

	patchScene(id: number, patch: { name?: string; index?: number }): Promise<State> {
		return this.#queued("PATCH", `scenes/${id}`, patch);
	}

	removeScene(id: number): Promise<State> {
		return this.#queued("DELETE", `scenes/${id}`);
	}

	patchShow(patch: Partial<Canvas> & { transition?: Transition }): Promise<State> {
		return this.#queued("PATCH", "show", patch);
	}

	undo(): Promise<State> {
		return this.#queued("POST", "undo");
	}

	redo(): Promise<State> {
		return this.#queued("POST", "redo");
	}

	// ---- On air ----

	/**
	 * Mute every input, hide the top layers, and cut to blank, in one request.
	 * Edits still waiting are dropped, or one could put a voice back on air.
	 */
	panic(): Promise<State> {
		const dropped = this.#queue.splice(0);
		this.#optimistic.clear();
		this.#publish();
		for (const edit of dropped) edit.done.reject(new Error("Panic came first"));
		return this.#command("POST", "panic");
	}

	/** Bring a scene to program by the show's transition. */
	take(id: number): Promise<State> {
		return this.#command("POST", `scenes/${id}/take`);
	}

	cut(id: number): Promise<State> {
		return this.#command("POST", `scenes/${id}/cut`);
	}

	/** Open a scene off air. The one on program closes the off-air stage. */
	offAir(id: number): Promise<State> {
		return this.#command("POST", `scenes/${id}/off-air`);
	}

	play(name: string): Promise<State> {
		return this.#command("POST", `sources/${encodeURIComponent(name)}/play`);
	}

	stop(name: string): Promise<State> {
		return this.#command("POST", `sources/${encodeURIComponent(name)}/stop`);
	}

	goLive(on: boolean): Promise<State> {
		return this.#command("POST", on ? "live/start" : "live/stop");
	}

	record(on: boolean): Promise<State> {
		return this.#command("POST", on ? "recording/start" : "recording/stop");
	}

	addDestination(destination: DestinationPatch): Promise<State> {
		return this.#command("POST", "destinations", destination);
	}

	patchDestination(id: string, patch: DestinationPatch): Promise<State> {
		return this.#command("PATCH", `destinations/${encodeURIComponent(id)}`, patch);
	}

	removeDestination(id: string): Promise<State> {
		return this.#command("DELETE", `destinations/${encodeURIComponent(id)}`);
	}

	// ---- Guests and pictures ----

	async invite(name: string): Promise<Invite> {
		const response = await this.#request("POST", "guests/invite", { name });
		return (await response.json()) as Invite;
	}

	/** Take a guest off every layer and stop renewing their token. */
	revoke(name: string): Promise<State> {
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
