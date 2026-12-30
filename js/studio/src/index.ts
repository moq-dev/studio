import { main } from "./producer/index.ts";

const root = document.getElementById("app");
if (!root) throw new Error("missing #app");
void main(root);
