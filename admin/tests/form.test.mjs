import assert from "node:assert/strict";
import test from "node:test";
import {
    blankDefinition,
    refName,
    selection,
    withOption,
} from "../python/stonetread_admin/assets/form.mjs";
import { serializeDefinition } from "../python/stonetread_admin/assets/format.mjs";

test("new form uses a sole alias, otherwise prompts for a choice or an explicit model", () => {
    assert.deepEqual(blankDefinition({}).model, { provider: "", name: "" });
    assert.equal(blankDefinition({ local: {}, fast: {} }).model, "");
    const draft = blankDefinition({ local: {} });
    assert.equal(draft.model, "local");
    assert.equal(Object.hasOwn(draft, "name"), false);
});

test("selection preserves order, scoped options and disabled or unlisted entries", () => {
    const chosen = new Set(["read", "write", "legacy", "lookup"]);
    const tool = { use: "write", approval: true };
    const selected = selection("tools", [tool, "legacy", "read"], chosen, new Map());
    assert.deepEqual(selected, [tool, "legacy", "read", "lookup"]);
    assert.deepEqual(selected.map(refName), ["write", "legacy", "read", "lookup"]);
});

test("removing then re-selecting a connector keeps its scoped account, approval and tools", () => {
    const cached = new Map();
    const github = { use: "github", approval: true, account: "team", tools: ["issues"] };
    const empty = selection("toolsets", [github], new Set(), cached);
    assert.deepEqual(empty, []);
    assert.deepEqual(selection("toolsets", empty, new Set(["github"]), cached), [github]);
    assert.deepEqual(selection("toolsets", empty, new Set(["github"]), new Map()), ["github"]);
});

test("only the requested option changes and an empty allowlist stays empty", () => {
    const base = { use: "db", account: "team", tools: [], approval: true };
    const result = withOption(base, "approval", undefined);
    assert.deepEqual(result, { use: "db", account: "team", tools: [] });
    assert.equal(base.approval, true);
    assert.deepEqual(withOption(result, "tools", undefined), { use: "db", account: "team" });
    assert.match(serializeDefinition({ toolsets: [result] }, "YAML"), /tools: \[\]/);
});

test("form changes retain advanced settings in the shared draft", () => {
    const spec = {
        key: "ops",
        model: { provider: "local", name: "test" },
        instructions: "first\nsecond",
        tools: ["lookup"],
        skills: ["guidelines"],
        params: { temperature: 0, thinking: false },
        metadata: { role: "DevOps", custom: [null, false] },
        tool_call_limits: { lookup: 2 },
        subagents: [
            { key: "review", timeout: "5m", description: "reviewer", context: "conversation" },
        ],
    };
    const draft = structuredClone(spec);
    draft.skills[0] = withOption(draft.skills[0], "preload", true);
    draft.tools[0] = withOption(draft.tools[0], "approval", true);
    draft.subagents = selection(
        "subagents",
        draft.subagents,
        new Set(["review", "writer"]),
        new Map(),
    );
    assert.deepEqual(JSON.parse(serializeDefinition(draft, "JSON")), {
        ...spec,
        skills: [{ use: "guidelines", preload: true }],
        tools: [{ use: "lookup", approval: true }],
        subagents: [...spec.subagents, { key: "writer" }],
    });
    assert.equal(withOption(draft.skills[0], "preload", undefined), "guidelines");
});
