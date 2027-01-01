import { readdir, readFile } from "node:fs/promises";
import { basename, join, relative, resolve } from "node:path";
import { chromium, type Locator, type Page } from "playwright";

type AssetResponse = {
	path: string;
	status: number;
	contentType: string;
	nosniff: string;
};

const root = resolve(import.meta.dir, "../..");
const dist = resolve(import.meta.dir, "dist");
const base = new URL(process.env.SMOKE_BASE_URL ?? "http://127.0.0.1:8080/");
const token = process.env.SMOKE_TOKEN ?? "smoke-token";

if (!base.pathname.endsWith("/")) base.pathname += "/";

function fail(message: string): never {
	throw new Error(`browser smoke failed: ${message}`);
}

async function files(path: string): Promise<string[]> {
	const entries = await readdir(path, { withFileTypes: true });
	const found: string[] = [];
	for (const entry of entries) {
		const full = join(path, entry.name);
		if (entry.isDirectory()) found.push(...(await files(full)));
		else if (entry.isFile()) found.push(relative(dist, full));
	}
	return found.sort();
}

function mime(path: string): string {
	const extension = basename(path).split(".").pop()?.toLowerCase();
	return (
		{
			html: "text/html",
			js: "text/javascript",
			mjs: "text/javascript",
			css: "text/css",
			json: "application/json",
			map: "application/json",
			svg: "image/svg+xml",
			wasm: "application/wasm",
			png: "image/png",
			jpg: "image/jpeg",
			jpeg: "image/jpeg",
			webp: "image/webp",
			ico: "image/x-icon",
			woff2: "font/woff2",
		}[extension ?? ""] ?? "application/octet-stream"
	);
}

function browserErrors(page: Page): { page: string[]; console: string[] } {
	const pageErrors: string[] = [];
	const consoleErrors: string[] = [];
	page.on("pageerror", (error) => pageErrors.push(error.stack ?? error.message));
	page.on("console", (message) => {
		if (message.type() === "error") consoleErrors.push(message.text());
	});
	return { page: pageErrors, console: consoleErrors };
}

function assertNoErrors(errors: { page: string[]; console: string[] }, pageName: string): void {
	if (errors.page.length || errors.console.length) {
		fail(
			`${pageName} reported errors\npage errors: ${errors.page.join("\n")}\nconsole errors: ${errors.console.join("\n")}`,
		);
	}
}

async function checkAssets(page: Page): Promise<void> {
	const paths = await files(dist);
	if (paths.length === 0) fail("the web build produced no files");
	for (const suffix of [".wasm.mjs", ".wasm.wasm"]) {
		if (!paths.some((path) => path.endsWith(suffix))) fail(`the web build omitted a libav ${suffix} asset`);
	}
	const responses = await page.evaluate(async (assets) => {
		const responses: AssetResponse[] = [];
		for (const path of assets) {
			const response = await fetch(`/${path}`, { cache: "no-store" });
			responses.push({
				path,
				status: response.status,
				contentType: response.headers.get("content-type") ?? "",
				nosniff: response.headers.get("x-content-type-options") ?? "",
			});
		}
		return responses;
	}, paths);
	for (const response of responses) {
		if (response.status !== 200) fail(`${response.path} returned HTTP ${response.status}`);
		if (!response.contentType.toLowerCase().startsWith(mime(response.path))) {
			fail(`${response.path} returned ${response.contentType || "no MIME type"}`);
		}
		if (response.nosniff.toLowerCase() !== "nosniff") {
			fail(`${response.path} is missing X-Content-Type-Options: nosniff`);
		}
	}
}

interface Show {
	revision: number;
	collection: { scenes: { id: number; items: { visible?: boolean }[] }[] };
	program_scene: number | null;
	off_air_scene: number | null;
}

async function state(page: Page): Promise<Show> {
	return page.evaluate(
		async ({ address, credential }) => {
			const response = await fetch(new URL("api/v1/state", address), {
				headers: { Authorization: `Bearer ${credential}` },
				cache: "no-store",
			});
			if (!response.ok) throw new Error(`state returned HTTP ${response.status}`);
			return (await response.json()) as Show;
		},
		{ address: base.href, credential: token },
	);
}

/** Wait for the mixer's own state, since the page shows an edit before the mixer accepts it. */
async function mixerState(page: Page, what: string, accepted: (show: Show) => boolean): Promise<Show> {
	const deadline = performance.now() + 30_000;
	for (;;) {
		const show = await state(page);
		if (accepted(show)) return show;
		if (performance.now() > deadline)
			fail(`the mixer never showed ${what}: ${JSON.stringify(show.collection.scenes)}`);
		await page.waitForTimeout(50);
	}
}

async function invite(page: Page): Promise<string> {
	return page.evaluate(
		async ({ address, credential }) => {
			const response = await fetch(new URL("api/v1/guests/invite", address), {
				method: "POST",
				headers: { Authorization: `Bearer ${credential}`, "Content-Type": "application/json" },
				body: JSON.stringify({ name: "Smoke guest" }),
				cache: "no-store",
			});
			if (!response.ok) throw new Error(`invite returned HTTP ${response.status}`);
			const body = (await response.json()) as { link?: unknown };
			if (typeof body.link !== "string") throw new Error("invite response had no link");
			return body.link;
		},
		{ address: base.href, credential: token },
	);
}

/** Add a scene, and wait for the stage to open it off air, which the page asks for once it exists. */
async function addScene(page: Page): Promise<void> {
	const before = (await state(page)).collection.scenes.length;
	await page.locator('button[title="Add a scene"]').click();
	await mixerState(
		page,
		"the new scene off air",
		({ collection: { scenes }, off_air_scene }) =>
			scenes.length === before + 1 && off_air_scene === scenes.at(-1)?.id,
	);
	await page.locator('.stage[data-tally="off-air"]').waitFor();
}

/** Cover the scene being edited with `color`, and return its row in the layer list. */
async function addColor(page: Page, color: string): Promise<Locator> {
	const layers = page.locator("li.layer").filter({ hasText: "Color" });
	const before = await layers.count();
	await page.getByRole("button", { name: "Add", exact: true }).first().click();
	// A color already in the show is offered by the same name further down.
	await page.locator(".kinds").getByRole("button", { name: "Color", exact: true }).click();
	const form = page.locator("form.entry");
	await form.locator('input[type="color"]').fill(color);
	await form.getByRole("button", { name: "Add", exact: true }).click();
	await layers.nth(before).waitFor();
	return layers.nth(before);
}

/** Wait until the canvas MoQ plays into, never the JPEG one, shows `color` all over. */
async function playing(page: Page, what: string, color: string): Promise<void> {
	const target = [1, 3, 5].map((at) => Number.parseInt(color.slice(at, at + 2), 16));
	const read = (target: number[] | undefined) => {
		const canvas = document.querySelector<HTMLCanvasElement>('canvas[data-preview="moq"]');
		if (!canvas?.width || !canvas.height) return target ? false : "no picture";
		const copy = new OffscreenCanvas(3, 3);
		const context = copy.getContext("2d");
		if (!context) throw new Error("no 2D canvas to sample with");
		context.drawImage(canvas, 0, 0, 3, 3);
		const { data } = context.getImageData(0, 0, 3, 3);
		if (!target) return Array.from(data).join(" ");
		// Limited-range 4:2:0 H.264 moves a channel by a few steps.
		return data.every((value, at) => Math.abs(value - (at % 4 === 3 ? 255 : target[at % 4])) <= 16);
	};
	try {
		await page.waitForFunction(read, target);
	} catch (error) {
		fail(`the MoQ canvas never showed ${what} ${color}: ${await page.evaluate(read, undefined)}\n${error}`);
	}
}

/** Play the private preview over MoQ, on the program and then off air, on one connection. */
async function preview(page: Page): Promise<void> {
	const program = "#c03020";
	const offAir = "#2050c0";
	const errors = browserErrors(page);
	const sockets: string[] = [];
	page.on("websocket", (socket) => {
		const url = new URL(socket.url());
		if (url.pathname === "/api/v1/moq") sockets.push(url.host);
	});

	await page.goto(`${base.href}#token=${encodeURIComponent(token)}`, { waitUntil: "domcontentloaded" });
	await page.locator('.topbar .link[data-status="connected"]').waitFor();
	const frame = page.locator(".stage .frame");
	try {
		await page.locator('.stage .frame[data-preview-mode="moq"]').waitFor();
	} catch (error) {
		fail(
			`the stage never played MoQ: mode ${await frame.getAttribute("data-preview-mode")}, ${sockets.length} connections\n${error}`,
		);
	}
	// Every mode from here on, so even a brief fall back to JPEGs shows.
	await frame.evaluate((frame) => {
		const modes: string[] = [];
		(window as Window & { __smokeModes?: string[] }).__smokeModes = modes;
		new MutationObserver(() => modes.push((frame as HTMLElement).dataset.previewMode ?? "")).observe(frame, {
			attributeFilter: ["data-preview-mode"],
		});
	});
	const steady = async (when: string) => {
		const modes = await page.evaluate(() => (window as Window & { __smokeModes?: string[] }).__smokeModes);
		if (modes?.length) fail(`the stage left MoQ ${when}: ${modes.join(", ")}`);
		if (!(await page.locator('canvas[data-preview="still"]').isHidden())) fail(`JPEGs cover the stage ${when}`);
		if (sockets.length !== 1) fail(`${sockets.length} MoQ connections ${when}, expected 1`);
		if (sockets[0] !== base.host) fail(`the preview plays from ${sockets[0]}, not ${base.host}`);
	};

	await addColor(page, program);
	await playing(page, "the program", program);
	await steady("on the program");

	await addScene(page);
	await addColor(page, offAir);
	await playing(page, "the off-air scene", offAir);
	await steady("off air");

	await page.getByRole("button", { name: "Back to program", exact: true }).click();
	await mixerState(page, "nothing off air", (show) => show.off_air_scene === null);
	await playing(page, "the program again", program);
	await steady("back on the program");
	assertNoErrors(errors, "preview page");
}

async function producer(page: Page): Promise<void> {
	const errors = browserErrors(page);
	const failedAssets: string[] = [];
	page.on("response", (response) => {
		const url = new URL(response.url());
		if (url.origin === base.origin && !url.pathname.startsWith("/api/") && response.status() >= 400) {
			failedAssets.push(`${url.pathname} returned HTTP ${response.status()}`);
		}
	});

	await page.addInitScript(() => {
		const received: string[] = [];
		const windowWithFrames = window as Window & { __smokeWsFrames?: string[] };
		windowWithFrames.__smokeWsFrames = received;
		const NativeWebSocket = window.WebSocket;
		window.WebSocket = new Proxy(NativeWebSocket, {
			construct(target, args, newTarget) {
				const socket = Reflect.construct(target, args, newTarget) as WebSocket;
				socket.addEventListener("message", (event) => received.push(String(event.data)));
				return socket;
			},
		}) as typeof WebSocket;
	});
	await page.goto(`${base.href}#token=${encodeURIComponent(token)}`, { waitUntil: "domcontentloaded" });
	await page.locator(".topbar").waitFor();
	await page.locator('.topbar .link[data-status="connected"]').waitFor();
	await checkAssets(page);

	const initial = await state(page);
	await addScene(page);
	// The first scene is the program, so opening it closes the one off air.
	const card = page.locator(".card").first();
	await card.getByRole("button", { name: "Edit off air", exact: true }).click();
	await page.locator('.stage[data-tally="program"]').waitFor();

	const layer = await addColor(page, "#123456");
	const items = (show: Show) => show.collection.scenes.flatMap((scene) => scene.items);
	const added = await mixerState(
		page,
		"the new scene and layer",
		(show) =>
			show.collection.scenes.length === initial.collection.scenes.length + 1 &&
			items(show).length === items(initial).length + 1,
	);
	const hidden = (show: Show) => items(show).filter((item) => item.visible === false).length;
	await layer.getByRole("button", { name: "Hide", exact: true }).click();
	await layer.getByRole("button", { name: "Show", exact: true }).waitFor();
	await mixerState(
		page,
		"the layer hidden",
		(show) => show.revision > added.revision && hidden(show) === hidden(added) + 1,
	);

	await page.waitForFunction((revision) => {
		const frames = (window as Window & { __smokeWsFrames?: string[] }).__smokeWsFrames ?? [];
		return frames.some((frame) => {
			const message = JSON.parse(frame) as { type?: string; ok?: boolean; revision?: number };
			return message.type === "ack" && message.ok === true && (message.revision ?? 0) > revision;
		});
	}, added.revision);

	const link = await invite(page);
	if (!link.startsWith(`${base.origin}/join/`)) fail(`invite link points at the wrong page: ${link}`);
	if (failedAssets.length) fail(failedAssets.join("\n"));
	assertNoErrors(errors, "producer page");

	const guest = await page.context().newPage();
	const guestErrors = browserErrors(guest);
	await guest.goto(link, { waitUntil: "domcontentloaded" });
	await guest.locator("#ready").waitFor();
	if ((await guest.locator("#name").textContent()) !== "Smoke guest")
		fail("minted invite did not render the guest name");
	if (await guest.locator("#error").isVisible()) fail("guest page displayed an error");
	assertNoErrors(guestErrors, "guest page");
	await guest.close();
}

const packageJson = JSON.parse(await readFile(join(root, "package.json"), "utf8")) as {
	devDependencies?: { playwright?: string };
};
const expectedPlaywright = process.env.PLAYWRIGHT_VERSION;
if (!expectedPlaywright) fail("PLAYWRIGHT_VERSION is unset; enter nix develop .#smoke");
if (packageJson.devDependencies?.playwright !== expectedPlaywright) {
	fail(`package.json pins Playwright ${packageJson.devDependencies?.playwright}, expected ${expectedPlaywright}`);
}

const browser = await chromium.launch({
	headless: true,
	args: ["--disable-gpu", "--no-sandbox"],
});
try {
	const context = await browser.newContext({
		ignoreHTTPSErrors: false,
		viewport: { width: 1280, height: 900 },
	});
	const stage = await context.newPage();
	await preview(stage);
	await stage.close();
	const page = await context.newPage();
	await producer(page);
	await context.close();
} finally {
	await browser.close();
}

console.log("browser smoke passed");
