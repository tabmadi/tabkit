import { test } from "bun:test";

test("ORD-010 bills each order once", () => {});

// ORD-011 is only in a comment, which is not a test name.
test("sends a receipt", { tag: ["@ORD-012"] }, () => {});
