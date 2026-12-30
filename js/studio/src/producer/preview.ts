/**
 * The picture on the stage. The program plays over MoQ where the mixer offers
 * a private preview and this browser can play it. JPEGs from the mixer cover
 * everything else: until the first MoQ frame paints, whenever it stops, and
 * while a scene is open off air, which only the mixer can show.
 *
 * @module
 */

import { Duration } from "@moq/clock";
import { Effect, type Getter, Signal } from "@moq/signals";
import type { Mixer, PreviewDescriptor } from "../api.ts";

/** Same-origin MoQ preview ticket and its two scoped broadcasts. */
export type Private = Extract<PreviewDescriptor, { mode: "moq" }>;

/** Something playing the private preview. */
export interface Playback {
	/** Whether it is showing the program right now. */
	ready: Getter<boolean>;
	/** Switch the watched route without dropping the connection. */
	switch?(broadcast: string): void;
	close(): void;
}

export interface PreviewOptions {
	mixer: Mixer;
	/** Play the private preview, from its descriptor alone. */
	play: (descriptor: Private, refresh: () => Promise<Private>) => Playback;
	/** Show one JPEG. */
	paint: (jpeg: Blob) => Promise<void>;
	/** Whether anyone can see the stage. */
	visible: Getter<boolean>;
}

/** At most this often, about 8 a second: enough to direct by, on any uplink. */
const FRAME_PERIOD = 120;

export class Preview {
	#mode = new Signal<"moq" | "frame">("frame");
	/** What the stage is showing. */
	readonly mode: Getter<"moq" | "frame"> = this.#mode;
	#error = new Signal<Error | undefined>(undefined);
	/** Why there is no picture. */
	readonly error: Getter<Error | undefined> = this.#error;
	#signals = new Effect();

	constructor({ mixer, play, paint, visible }: PreviewOptions) {
		const descriptor = new Signal<Private | undefined>(undefined);
		this.#signals.run((effect) => {
			if (effect.get(mixer.status) !== "connected" || effect.get(descriptor) !== undefined) return;
			const ask = () => {
				effect.spawn(async () => {
					let delay = 200;
					while (!effect.abort.aborted && descriptor.peek() === undefined) {
						try {
							const answer = await mixer.preview();
							if (!effect.abort.aborted) descriptor.set(answer.mode === "moq" ? answer : undefined);
							if (answer.mode !== "moq") return;
						} catch (error) {
							// The JPEGs say so if the mixer is gone, while this loop keeps
							// trying after a transient control request failure.
							console.warn("could not ask for the private preview", error);
						}
						await new Promise<void>((resolve) => {
							effect.timer(resolve, Duration.millis(delay));
							effect.abort.addEventListener("abort", () => resolve(), { once: true });
						});
						delay = Math.min(delay * 2, 5000);
					}
				});
			};
			ask();
		});

		this.#signals.run((effect) => {
			const offer = effect.get(descriptor);
			if (!offer) return;
			const offAir = effect.computed((effect) => (effect.get(mixer.show)?.off_air_scene ?? null) !== null);
			const playback = play(offer, async () => {
				const answer = await mixer.preview();
				if (answer.mode !== "moq") throw new Error("the mixer no longer offers a MoQ preview");
				return answer;
			});
			effect.cleanup(() => {
				playback.close();
				this.#mode.set("frame");
			});
			effect.run((effect) => {
				const elsewhere = effect.get(offAir) !== false;
				playback.switch?.(elsewhere ? offer.off_air : offer.program);
			});
			effect.run((effect) => this.#mode.set(effect.get(playback.ready) ? "moq" : "frame"));
		});

		this.#signals.run((effect) => {
			if (effect.get(this.#mode) === "moq" || !effect.get(visible)) return;
			if (effect.get(mixer.status) !== "connected") return;
			effect.spawn(async () => {
				while (!effect.abort.aborted) {
					const next = new Promise<void>((resolve) => {
						effect.timer(resolve, Duration.millis(FRAME_PERIOD));
						effect.abort.addEventListener("abort", () => resolve(), { once: true });
					});
					try {
						const jpeg = await mixer.frame("stage");
						if (effect.abort.aborted) return;
						if (jpeg) await paint(jpeg);
						this.#error.set(undefined);
					} catch (error) {
						this.#error.set(error instanceof Error ? error : new Error(String(error)));
					}
					await next;
				}
			});
		});
	}

	close(): void {
		this.#signals.close();
	}
}

/** Whether the page is in view, following tab switches. */
export function pageVisible(effect: Effect): Getter<boolean> {
	const visible = new Signal(!document.hidden);
	effect.event(document, "visibilitychange", () => visible.set(!document.hidden));
	return visible;
}

/**
 * Keep `canvas` showing small JPEGs of a scene or source every `period`
 * milliseconds while it is on screen. `canvas` has the `blank` class while there is no picture.
 */
export function thumbnail(
	effect: Effect,
	mixer: Mixer,
	canvas: HTMLCanvasElement,
	of: { scene: number } | { source: string },
	period: number,
): void {
	const seen = new Signal(false);
	const observer = new IntersectionObserver((entries) => seen.set(entries.at(-1)?.isIntersecting ?? false));
	observer.observe(canvas);
	effect.cleanup(() => observer.disconnect());
	const visible = pageVisible(effect);
	canvas.classList.add("blank");
	effect.run((effect) => {
		if (!effect.get(seen) || !effect.get(visible) || effect.get(mixer.status) !== "connected") return;
		effect.spawn(async () => {
			while (!effect.abort.aborted) {
				const next = new Promise<void>((resolve) => {
					effect.timer(resolve, Duration.millis(period));
					effect.abort.addEventListener("abort", () => resolve(), { once: true });
				});
				// A scene or source removed meanwhile takes this canvas with it.
				const jpeg = await mixer.frame(of).catch(() => undefined);
				if (effect.abort.aborted) return;
				if (jpeg) await paint(canvas, jpeg);
				canvas.classList.toggle("blank", !jpeg);
				await next;
			}
		});
	});
}

/** Draw a JPEG over the whole of `canvas`, at the JPEG's own size. */
export async function paint(canvas: HTMLCanvasElement, jpeg: Blob): Promise<void> {
	const picture = await createImageBitmap(jpeg);
	if (canvas.width !== picture.width || canvas.height !== picture.height) {
		canvas.width = picture.width;
		canvas.height = picture.height;
	}
	canvas.getContext("2d")?.drawImage(picture, 0, 0);
	picture.close();
}
