/**
 * The join page: a guest opens the studio's link and publishes their camera,
 * microphone, and screen into the studio's room, following moq-room's
 * `{name}/camera.hang` and `{name}/screen.hang`, and plays the show the studio
 * sends back.
 *
 * @module
 */

import * as Publish from "@moq/publish";
import { Effect } from "@moq/signals";
import type { Link } from "./link.ts";
import { element, fail, forget, read, remember, sessionErrors } from "./page.ts";
import { captureErrors, type Preferences, Session } from "./session.ts";

/** Where the fragment is kept once it leaves the address bar, so a reload rejoins. */
const STORED = "moq-studio-join";

type Greenroom = Preferences & { stream?: MediaStream };

const defaultGreenroom = (): Greenroom => ({
	cameraEnabled: true,
	microphoneEnabled: true,
});

/** Publish into the room until the guest leaves. Returns how to leave. */
function join(link: Link, preferences: Preferences): () => void {
	const signals = new Effect();
	const session = new Session(link, {
		preferences,
		canvas: element<HTMLCanvasElement>("show"),
		onRenew: (link) => remember(STORED, link),
	});
	signals.cleanup(() => session.close());
	const { connection, renewalError, show, local } = session;

	const preview = new Publish.Preview.Renderer({
		canvas: element<HTMLCanvasElement>("preview"),
		frames: local.camera.capture.out.frames,
		display: local.camera.capture.out.display,
		flip: true,
	});
	signals.cleanup(() => preview.close());

	signals.run((effect) => {
		const messages = captureErrors(effect, local);
		const cameraError = local.camera.error ? effect.get(local.camera.error) : undefined;
		const screenError = local.screen.error ? effect.get(local.screen.error) : undefined;
		const capture = element("capture");
		capture.textContent = messages.join(" ");
		capture.hidden = messages.length === 0;
		const retryCamera = element<HTMLButtonElement>("retry-camera");
		retryCamera.hidden = !cameraError;
		const retryScreen = element<HTMLButtonElement>("retry-screen");
		retryScreen.hidden = !screenError;
		element("capture-actions").hidden = !cameraError && !screenError;
	});

	const retryCamera = element<HTMLButtonElement>("retry-camera");
	signals.event(retryCamera, "click", () => local.camera.retry?.());
	const retryScreen = element<HTMLButtonElement>("retry-screen");
	signals.event(retryScreen, "click", () => local.screen.retry?.());

	signals.run((effect) => {
		const status = effect.get(show.broadcast.out.status);
		const waiting = effect.get(show.renderer.painted) === undefined || status !== "live";
		element("waiting").hidden = !waiting;
	});

	signals.run((effect) => {
		const status = effect.get(connection.status);
		element("status").textContent = status.charAt(0).toUpperCase() + status.slice(1);
		element("status-dot").className = `dot ${status}`;
	});
	sessionErrors(signals, connection.error, renewalError, [
		["broadcast", show.broadcast.out.error],
		["video source", show.video.source.out.error],
		["video decoder", show.video.out.error],
		["audio source", show.audio.source.out.error],
		["audio decoder", show.audio.out.error],
		["video renderer", show.renderer.out.error],
	]);

	const toggles = [
		["camera", local.camera.enabled],
		["microphone", local.microphone.enabled],
		["screen", local.screen.enabled],
	] as const;
	for (const [id, enabled] of toggles) {
		const button = element<HTMLButtonElement>(id);
		signals.event(button, "click", () => enabled.set(!enabled.peek()));
		signals.run((effect) => {
			button.setAttribute("aria-pressed", String(effect.get(enabled)));
		});
	}

	return () => signals.close();
}

function main(): void {
	let link: Link;
	try {
		link = read(STORED);
	} catch (err) {
		fail(err);
		return;
	}

	element("name").textContent = link.name;
	element("ready").hidden = false;
	const greenroom = defaultGreenroom();
	const check = element<HTMLButtonElement>("check-media");
	const preview = element<HTMLVideoElement>("greenroom-preview");
	const greenroomBox = element("greenroom");
	const cameraDevice = element<HTMLSelectElement>("camera-device");
	const microphoneDevice = element<HTMLSelectElement>("microphone-device");
	const cameraToggle = element<HTMLButtonElement>("ready-camera");
	const microphoneToggle = element<HTMLButtonElement>("ready-microphone");
	const meter = element<HTMLElement>("microphone-level");
	let levelContext: AudioContext | undefined;
	let levelSource: MediaStreamAudioSourceNode | undefined;
	let levelAnalyser: AnalyserNode | undefined;
	let levelFrame: number | undefined;
	let mediaRequest = 0;

	const stopLevel = () => {
		if (levelFrame !== undefined) cancelAnimationFrame(levelFrame);
		levelFrame = undefined;
		levelSource?.disconnect();
		levelSource = undefined;
		levelAnalyser = undefined;
		void levelContext?.close();
		levelContext = undefined;
		meter.setAttribute("value", "0");
	};
	const startLevel = (stream: MediaStream) => {
		if (!stream.getAudioTracks().length) {
			stopLevel();
			return;
		}
		if (!levelContext) levelContext = new AudioContext();
		void levelContext.resume();
		levelAnalyser = levelContext.createAnalyser();
		levelAnalyser.fftSize = 256;
		levelSource = levelContext.createMediaStreamSource(stream);
		levelSource.connect(levelAnalyser);
		const values = new Uint8Array(levelAnalyser.frequencyBinCount);
		const draw = () => {
			if (!levelAnalyser) return;
			levelAnalyser.getByteTimeDomainData(values);
			let peak = 0;
			for (const value of values) peak = Math.max(peak, Math.abs(value - 128) / 128);
			meter.setAttribute("value", String(peak));
			levelFrame = requestAnimationFrame(draw);
		};
		draw();
	};
	const stopPreview = () => {
		mediaRequest += 1;
		greenroom.stream?.getTracks().forEach((track) => {
			track.stop();
		});
		greenroom.stream = undefined;
		preview.srcObject = null;
		stopLevel();
	};
	const setDevices = async () => {
		if (!navigator.mediaDevices) throw new Error("Camera and microphone capture needs a secure page.");
		const devices = await navigator.mediaDevices.enumerateDevices();
		const fill = (select: HTMLSelectElement, kind: MediaDeviceKind, selected: string | undefined) => {
			const available = devices.filter((device) => device.kind === kind);
			select.replaceChildren();
			for (const device of available) {
				const option = new Option(
					device.label || (kind === "videoinput" ? "Camera" : "Microphone"),
					device.deviceId,
				);
				option.selected = device.deviceId === selected;
				select.add(option);
			}
			return available.some((device) => device.deviceId === selected) ? selected : undefined;
		};
		greenroom.cameraId = fill(cameraDevice, "videoinput", greenroom.cameraId);
		greenroom.microphoneId = fill(microphoneDevice, "audioinput", greenroom.microphoneId);
	};
	const updateToggle = (button: HTMLButtonElement, enabled: boolean) => {
		button.setAttribute("aria-pressed", String(enabled));
	};
	const checkMedia = async () => {
		if (!navigator.mediaDevices) {
			fail("Camera and microphone capture needs a secure page.");
			return;
		}
		stopPreview();
		const request = mediaRequest;
		greenroomBox.hidden = false;
		element("error").hidden = true;
		try {
			if (!greenroom.cameraEnabled && !greenroom.microphoneEnabled) {
				preview.hidden = true;
				await setDevices();
				return;
			}
			const video = greenroom.cameraEnabled
				? { deviceId: greenroom.cameraId ? { exact: greenroom.cameraId } : undefined }
				: false;
			const audio = greenroom.microphoneEnabled
				? { deviceId: greenroom.microphoneId ? { exact: greenroom.microphoneId } : undefined }
				: false;
			if (greenroom.microphoneEnabled) {
				levelContext = new AudioContext();
				void levelContext.resume();
			}
			let stream: MediaStream;
			try {
				stream = await navigator.mediaDevices.getUserMedia({ video, audio });
			} catch (first) {
				if (request !== mediaRequest || !greenroom.cameraEnabled || !greenroom.microphoneEnabled) throw first;
				try {
					stream = await navigator.mediaDevices.getUserMedia({ video, audio: false });
					greenroom.microphoneEnabled = false;
					updateToggle(microphoneToggle, false);
				} catch {
					stream = await navigator.mediaDevices.getUserMedia({ video: false, audio });
					greenroom.cameraEnabled = false;
					updateToggle(cameraToggle, false);
				}
			}
			if (request !== mediaRequest) {
				stream.getTracks().forEach((track) => {
					track.stop();
				});
				return;
			}
			const cameraId = stream.getVideoTracks()[0]?.getSettings().deviceId;
			const microphoneId = stream.getAudioTracks()[0]?.getSettings().deviceId;
			if (cameraId) greenroom.cameraId = cameraId;
			if (microphoneId) greenroom.microphoneId = microphoneId;
			greenroom.stream = stream;
			preview.srcObject = stream;
			preview.hidden = !greenroom.cameraEnabled;
			startLevel(stream);
			await setDevices();
		} catch (err) {
			if (request === mediaRequest) {
				stopLevel();
				fail(err);
			}
		}
	};
	check.addEventListener("click", () => void checkMedia());
	cameraToggle.addEventListener("click", () => {
		greenroom.cameraEnabled = !greenroom.cameraEnabled;
		updateToggle(cameraToggle, greenroom.cameraEnabled);
		if (!greenroomBox.hidden) void checkMedia();
	});
	microphoneToggle.addEventListener("click", () => {
		greenroom.microphoneEnabled = !greenroom.microphoneEnabled;
		updateToggle(microphoneToggle, greenroom.microphoneEnabled);
		if (!greenroomBox.hidden) void checkMedia();
	});
	cameraDevice.addEventListener("change", () => {
		greenroom.cameraId = cameraDevice.value || undefined;
		if (!greenroomBox.hidden) void checkMedia();
	});
	microphoneDevice.addEventListener("change", () => {
		greenroom.microphoneId = microphoneDevice.value || undefined;
		if (!greenroomBox.hidden) void checkMedia();
	});
	navigator.mediaDevices?.addEventListener("devicechange", () => void setDevices().catch(fail));

	// Capture starts on a click, which some phones require before they open the camera.
	let leave: (() => void) | undefined;
	element("join").addEventListener("click", () => {
		stopPreview();
		element("ready").hidden = true;
		element("error").hidden = true;
		element("joined").hidden = false;
		// Leaving forgot the link, so a reload after joining again needs it back.
		remember(STORED, link);
		leave?.();
		const show = element<HTMLCanvasElement>("show");
		show.replaceWith(show.cloneNode());
		leave = join(link, greenroom);
	});
	element("leave").addEventListener("click", () => {
		leave?.();
		leave = undefined;
		forget(STORED);
		element("joined").hidden = true;
		element("ready").hidden = false;
		stopPreview();
	});
	window.addEventListener("pagehide", stopPreview);
}

main();
