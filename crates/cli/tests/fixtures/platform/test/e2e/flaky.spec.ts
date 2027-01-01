import { test } from "@playwright/test";

test("a quarantined test with no issue", { tag: ["@quarantine"] }, async () => {});

test(
  "a quarantined test with its issue",
  { tag: ["@quarantine"], annotation: { type: "issue", description: "https://forge.example.org/o/r/issues/12" } },
  async () => {},
);
