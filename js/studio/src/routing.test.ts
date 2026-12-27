import { expect, test } from "bun:test";
import { guestRedirect } from "./routing.ts";

const root = "https://join.studio.moq.dev/";
const invite = "#url=https%3a%2f%2frelay.example%2froom&name=Alice%20Smith&jwt=a.b.c&generation=0&extra=%2b";

test("legacy invites keep the entire original fragment when moving to /join/", () => {
	expect(guestRedirect(new URL(`${root}?lang=en${invite}`))?.href).toBe(`${root}join/?lang=en${invite}`);
});

test("producer links, invalid invites and other hosts or paths stay put", () => {
	for (const href of [
		root,
		`${root}#mixer=https://mixer.example&token=abc`,
		`${root}#url=https://relay.example&name=alice&jwt=t`,
		root + invite.replace("generation=0", "generation=-1"),
		`https://studio.moq.dev/${invite}`,
		`${root}join/${invite}`,
	]) {
		expect(guestRedirect(new URL(href))).toBeUndefined();
	}
});
