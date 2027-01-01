import { readdir, readFile } from "node:fs/promises";
import { basename, join, relative, resolve } from "node:path";
import { chromium, type Page } from "playwright";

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
	collection: { scenes: { items: { visible?: boolean }[] }[] };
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
	await page.locator('button[title="Add a scene"]').click();
	const card = page.locator(".card").first();
	await card.waitFor();
	await card.getByRole("button", { name: "Edit off air", exact: true }).click();

	await page.getByRole("button", { name: "Add", exact: true }).first().click();
	await page.getByRole("button", { name: "Color", exact: true }).click();
	const form = page.locator("form.entry");
	await form.locator('input[type="color"]').fill("#123456");
	await form.getByRole("button", { name: "Add", exact: true }).click();
	const layer = page.locator("li.layer").filter({ hasText: "Color" }).first();
	await layer.waitFor();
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
	const page = await context.newPage();
	await producer(page);
	await context.close();
} finally {
	await browser.close();
}

console.log("browser smoke passed");
