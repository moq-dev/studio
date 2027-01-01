/**
 * What every panel shares: the mixer, what is selected, and how a failure is
 * said out loud. Actions made of several commands live here too, apart from
 * the DOM so they can be tested.
 *
 * @module
 */

import { Signal } from "@moq/signals";
import { gesture, type ItemPatch, type Mixer } from "../api.ts";
import { fit, lowerThird, place, round, type Size, UNCROPPED } from "./geometry.ts";
import { editing, find, type Place, placed, type Rect, type Source, unique } from "./state.ts";

/** What a picture is taken to be shaped like until the mixer has seen one. */
const WIDESCREEN: Size = { width: 1920, height: 1080 };
/** How long a new file or broadcast gets to say its size before it is placed anyway. */
const SIZE_WAIT = 1500;

export interface Notice {
	id: number;
	text: string;
	tone: "bad" | "good";
}

export class Studio {
	readonly mixer: Mixer;
	/** The layer the stage and inspector act on. */
	readonly selected = new Signal<number | undefined>(undefined);
	/** Whether dragging a handle trims the picture rather than resizing it. */
	readonly cropping = new Signal(false);
	/** Whether this browser plays the show's sound. */
	readonly monitor = new Signal(false);
	/** Whether the host is in the room, and so hears the show without themselves. */
	readonly hosting = new Signal(false);
	readonly notices = new Signal<readonly Notice[]>([]);
	#notice = 0;

	constructor(mixer: Mixer) {
		this.mixer = mixer;
	}

	notify(text: string, tone: Notice["tone"] = "bad"): void {
		const notice = { id: this.#notice++, text, tone };
		this.notices.update((notices) => [...notices.slice(-3), notice]);
		setTimeout(() => this.dismiss(notice.id), 6000);
	}

	dismiss(id: number): void {
		this.notices.update((notices) => notices.filter((notice) => notice.id !== id));
	}

	/** Run `action`, saying what could not be done if it fails, and `hint` at a likely fix. */
	act(what: string, action: Promise<unknown>, hint?: string): void {
		void this.attempt(what, action, hint);
	}

	/** {@link act}, settling once `action` does, so a field can show what the mixer made of it. */
	async attempt(what: string, action: Promise<unknown>, hint?: string): Promise<void> {
		try {
			await action;
		} catch (error) {
			const reason = error instanceof Error ? error.message : String(error);
			this.notify(`Could not ${what}: ${reason}.${hint ? ` ${hint}` : ""}`);
		}
	}

	/** Change the selected layer, if there still is one. */
	patchSelected(what: string, patch: ItemPatch, gesture?: number): void {
		this.patchLayer(what, this.selected.peek(), patch, gesture);
	}

	/** Change the layer `id` names, if it is still being edited. */
	patchLayer(what: string, id: number | undefined, patch: ItemPatch, gesture?: number): void {
		const show = this.mixer.show.peek();
		const found = show && find(show, id);
		if (found) this.act(what, this.mixer.patchItem(found.item.id, patch, gesture));
	}

	/** Remove the selected layer. Its source stays in the show, and in the mix, to place again. */
	removeSelected(): void {
		const show = this.mixer.show.peek();
		const found = show && find(show, this.selected.peek());
		if (!found) return;
		this.selected.set(undefined);
		this.act("remove the layer", this.mixer.removeItem(found.item.id));
	}

	/** Copy the selected layer, nudged so both can be seen. */
	duplicateSelected(): void {
		const show = this.mixer.show.peek();
		const found = show && find(show, this.selected.peek());
		if (!found) return;
		const { id: _, ...copy } = found.item;
		const rect = { ...copy.rect, x: copy.rect.x + 40, y: copy.rect.y + 40 };
		this.act(
			"duplicate the layer",
			this.mixer.addItem(found.place, { ...copy, rect }).then((id) => this.selected.set(id)),
		);
	}

	/**
	 * Add a source under a name based on `name` and place it. Off air, this never
	 * puts a guest's voice on air: only the mixer does, once it is taken.
	 */
	async create(name: string, source: Source, where?: Place): Promise<void> {
		const show = this.mixer.show.peek();
		const target = where ?? (show && editing(show)?.id);
		// Asked first, or a source nothing can place would be left in the show.
		if (!show || target === undefined) throw new Error("pick a scene first");
		const free = unique(name, Object.keys(show.collection.sources));
		const editGesture = gesture();
		const created = await this.mixer.putSource(free, source, editGesture);
		try {
			await this.placeSource(free, target, editGesture);
		} catch (error) {
			const latest = this.mixer.show.peek();
			if (latest && !placed(latest, free)) {
				try {
					await this.mixer.removeSource(free, created.revision);
				} catch {
					/* preserve the placement error */
				}
			}
			throw error;
		}
	}

	/** Place an existing source in `where`, or the scene being edited, and select it. */
	async placeSource(name: string, where?: Place, editGesture?: number): Promise<void> {
		const show = this.mixer.show.peek();
		const target = where ?? (show && editing(show)?.id);
		if (!show || target === undefined) throw new Error("pick a scene first");
		const source = show.collection.sources[name];
		const size = await this.#size(name, source);
		const latest = this.mixer.show.peek() ?? show;
		const { canvas, scenes, top } = latest.collection;
		const items = target === "top" ? top : (scenes.find((scene) => scene.id === target)?.items ?? []);

		if (source?.kind === "color") {
			// A color fills the canvas, so it goes behind the rest and shows only once there.
			const rect = { x: 0, y: 0, width: canvas.width, height: canvas.height };
			const behind = target !== "top" && items.length > 0;
			const id = await this.mixer.addItem(
				target,
				{ source: name, rect, index: behind ? 0 : undefined, visible: true },
				editGesture,
			);
			this.selected.set(id);
			return;
		}
		let rect: Rect;
		if (source?.kind === "text") rect = lowerThird(canvas, size);
		else rect = place(canvas, size, target !== "top" && items.length === 0);
		this.selected.set(await this.mixer.addItem(target, { source: name, rect }, editGesture));
	}

	/** Show another source in the selected layer, whole and inside the box the old one had. */
	async swap(name: string): Promise<void> {
		const show = this.mixer.show.peek();
		const found = show && find(show, this.selected.peek());
		if (!show || !found || found.item.source === name) return;
		const size = this.sizeOf(name);
		const rect = size ? round(fit(found.item.rect, size)) : found.item.rect;
		await this.attempt(
			"swap the source",
			this.mixer.patchItem(found.item.id, { source: name, rect, crop: UNCROPPED }),
		);
	}

	/** A source's picture size, if it is known. */
	sizeOf(name: string): Size | undefined {
		const collection = this.mixer.show.peek()?.collection;
		const kind = collection?.sources[name]?.kind;
		if (kind === "scene") return collection?.canvas;
		return this.mixer.conditions.peek()[name]?.size;
	}

	/** Wait for the paired telemetry size, which is published as soon as the source opens. */
	async #size(name: string, source: Source | undefined): Promise<Size> {
		if (source?.kind === "color") return WIDESCREEN;
		const known = this.sizeOf(name);
		if (known) return known;
		return new Promise((resolve) => {
			const finish = (size: Size) => {
				stop();
				clearTimeout(timer);
				resolve(size);
			};
			const timer = setTimeout(() => finish(WIDESCREEN), SIZE_WAIT);
			const stop = this.mixer.conditions.subscribe((conditions) => {
				const size = conditions[name]?.size;
				if (size) finish(size);
			});
		});
	}

	/** Copy a scene and its layers under a free name, next to the original. */
	async duplicateScene(id: number): Promise<void> {
		const show = this.mixer.show.peek();
		if (!show?.collection.scenes.some((scene) => scene.id === id)) return;
		await this.mixer.duplicateScene(id);
	}

	/** Remove a source no layer places. */
	async forget(name: string): Promise<void> {
		const show = this.mixer.show.peek();
		if (show && !placed(show, name)) await this.mixer.removeSource(name);
	}
}
