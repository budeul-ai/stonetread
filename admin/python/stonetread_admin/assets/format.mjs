// Only format checked SDK records. Parsing and validation stay in the SDK.
const order = [
    "key",
    "name",
    "description",
    "model",
    "instructions",
    "params",
    "skills",
    "tools",
    "toolsets",
    "subagents",
    "max_steps",
    "max_tool_calls",
    "tool_call_limits",
    "metadata",
];

export function compact(spec) {
    const entry = {};
    // Rust and Python may serialize fields in different orders.
    for (const key of new Set([...order, ...Object.keys(spec)])) {
        let v = spec[key];
        if (v == null || (Array.isArray(v) && !v.length)) continue;
        if (key === "params")
            v = Object.fromEntries(Object.entries(v).filter(([, value]) => value != null));
        if (["params", "metadata", "tool_call_limits"].includes(key) && !Object.keys(v).length)
            continue;
        entry[key] = v;
    }
    return entry;
}

function quoted(value) {
    // YAML has additional Unicode line separators and non-printable characters.
    return JSON.stringify(value).replace(
        /[\x7f-\x9f\u2028\u2029\ufffe\uffff]/g,
        (c) => "\\u" + c.charCodeAt(0).toString(16).padStart(4, "0"),
    );
}

function reference(ref) {
    if (typeof ref === "string") return "  - " + quoted(ref);
    const first = Object.hasOwn(ref, "use") ? "use" : "key";
    const fields = [first, ...Object.keys(ref).filter((k) => k !== first)];
    // Keep empty member lists: tools: [] deliberately grants no members.
    return "  - " + fields.map((k) => k + ": " + quoted(ref[k])).join("\n    ");
}

function yaml(key, value) {
    if (Array.isArray(value)) return key + ":\n" + value.map(reference).join("\n");
    if (
        key === "instructions" &&
        value.includes("\n") &&
        value.trim() &&
        !/[\x00-\x09\x0b-\x1f\x7f-\x9f\u2028\u2029\ufffe\uffff]|\n\n$/.test(value)
    ) {
        const end = value.endsWith("\n");
        const body = end ? value.slice(0, -1) : value;
        return (
            "instructions: |2" +
            (end ? "" : "-") +
            "\n" +
            body
                .split("\n")
                .map((s) => "  " + s)
                .join("\n")
        );
    }
    return key + ": " + quoted(value);
}

export function serializeDefinition(spec, format) {
    const value = compact(spec);
    if (format === "JSON") return JSON.stringify(value, null, 2);
    const rows = Object.entries(value).map(([k, v]) => yaml(k, v));
    if (rows.at(-1)?.startsWith("instructions: |2\n")) rows.push("");
    return rows.join("\n");
}
