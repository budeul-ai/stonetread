import { compact, serializeDefinition } from "./format.mjs";

// Both adapters serve the same UI. API values always enter the DOM as text.
const $ = (id) => document.getElementById(id);
const source = $("source");
const text = (tag, value, cls) => {
    const el = document.createElement(tag);
    el.textContent = value;
    if (cls) el.className = cls;
    return el;
};
const buttons = [...document.querySelectorAll("#tabs button")];
let user,
    rows = [],
    active,
    original = "",
    dirty = false,
    latest,
    revisions = [];
let after = null,
    pages = 0;
let sequence = 0,
    pending = false,
    tab = "editor";
let format = "YAML";
const codes = {
    UNAUTHORIZED: "로그인이 필요합니다. 앱에서 다시 로그인하세요.",
    FORBIDDEN: "이 작업을 수행할 권한이 없습니다.",
    AGENT_ALREADY_EXISTS: "이미 등록됐거나 삭제된 키입니다. 다른 키를 사용하세요.",
    AGENT_NOT_FOUND: "삭제됐거나 찾을 수 없는 Agent입니다.",
    AGENT_REVISION_CONFLICT: "최신 게시본과 버전이 다릅니다. 초안은 유지했습니다.",
    STORE_FAILED: "저장소에 연결할 수 없습니다. 잠시 후 다시 시도하세요.",
    IF_MATCH_REQUIRED: "대상 버전을 불러온 후 다시 시도하세요.",
    INVALID_ARGUMENT: "정의의 형식과 값을 확인하세요.",
    TOO_LARGE: "정의 크기는 256 KiB 이하여야 합니다.",
};
function notice(value = "", error = false) {
    $("notice").hidden = !value;
    $("notice").classList.toggle("error", error);
    $("notice").textContent = value;
}
function errors(err) {
    const el = $("issues");
    el.hidden = !err?.issues?.length;
    el.replaceChildren(...(err?.issues ?? []).map((i) => text("p", i.path + " · " + i.message)));
}
function report(err) {
    notice(codes[err.code] || err.message || "요청을 처리하지 못했습니다.", true);
    errors(err);
}
const target = (key) => "?key=" + encodeURIComponent(key);
const request = async (path, method = "GET", body, revision) => {
    const headers = { "X-StoneTread-Admin": "1" };
    if (body !== undefined)
        headers["Content-Type"] = path.startsWith("test?")
            ? "text/plain"
            : "application/" + format.toLowerCase();
    if (revision) headers["If-Match"] = '"' + revision + '"';
    const response = await fetch("./api/" + path, {
        method,
        headers,
        body,
        cache: "no-store",
        redirect: "error",
    });
    if (response.status === 204) return;
    if (response.status === 413) throw { code: "TOO_LARGE" };
    if (!response.headers.get("content-type")?.includes("application/json"))
        throw new Error("관리 서버 응답을 확인하세요.");
    const data = JSON.parse(await response.text(), (_, v) => {
        if (typeof v === "number" && Number.isInteger(v) && !Number.isSafeInteger(v))
            throw new Error("정밀도를 보존하려면 이 정의의 큰 정수는 SDK에서 편집하세요.");
        return v;
    });
    if (!response.ok) throw data;
    return data;
};
function menu(open) {
    document.body.classList.toggle("open", open);
    $("menu").setAttribute("aria-expanded", String(open));
    if (open) $("search").focus();
}
$("menu").onclick = () => menu(true);
document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && document.body.classList.contains("open")) {
        menu(false);
        $("menu").focus();
    }
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s" && tab === "editor") {
        e.preventDefault();
        if (!$("save").hidden && !$("save").disabled && !$("confirm").open) $("save").click();
    }
});
document.querySelector("main").addEventListener("pointerdown", () => menu(false));
window.addEventListener("beforeunload", (e) => {
    if (dirty && (active || original !== source.value)) {
        e.preventDefault();
        e.returnValue = true;
    }
});
const confirm = (question, detail, action, key) =>
    new Promise((resolve) => {
        const dialog = $("confirm");
        $("question").textContent = question;
        $("detail").textContent = detail;
        $("verify").hidden = !key;
        $("confirm-key").value = "";
        $("accept").textContent = action;
        $("accept").disabled = !!key;
        $("confirm-key").oninput = () => {
            $("accept").disabled = $("confirm-key").value !== key;
        };
        $("accept").onclick = () => dialog.close("ok");
        $("cancel").onclick = () => dialog.close("cancel");
        dialog.returnValue = "";
        dialog.onclose = () => resolve(dialog.returnValue === "ok");
        dialog.showModal();
        (key ? $("confirm-key") : $("cancel")).focus();
    });
function sync() {
    if (!user) return;
    $("new").hidden = !user.edit;
    $("save").hidden = !user.edit;
    $("remove").hidden = !active || !user.delete || user.protected.includes(active.spec.key);
    $("remove").disabled = pending || dirty;
    $("save").disabled = pending || !dirty || !!latest;
    $("new").disabled = $("refresh").disabled = $("more").disabled = pending;
    $("check").disabled = pending;
    $("format").disabled = pending;
    source.readOnly = !user.edit || pending;
    $("rebase").disabled = $("discard").disabled = pending;
    $("dirty").hidden = !dirty;
    $("restore").hidden = !user.edit;
    $("restore").disabled = pending || !revisions.length || !selected()?.spec;
    $("run").disabled = pending || dirty || !!latest;
    $("older").disabled = pending;
    $("conflict").hidden = !latest;
    for (const button of buttons) {
        const name = button.dataset.tab;
        button.hidden = name !== "editor" && (!active || !user[name]);
        button.disabled = pending || (!active && !user.edit);
        button.setAttribute("aria-pressed", String(tab === name));
        $(name).hidden = tab !== name || (!active && !user.edit);
    }
}
async function task(fn) {
    if (pending) return;
    pending = true;
    sync();
    notice();
    errors();
    try {
        await fn();
    } catch (err) {
        report(err);
    } finally {
        pending = false;
        sync();
    }
}
function drawRows() {
    const term = $("search").value.toLowerCase().trim();
    const shown = rows.filter((a) => [a.key, a.name].some((x) => x?.toLowerCase().includes(term)));
    $("count").textContent = rows.length + ($("more").hidden ? "" : "+");
    $("agents").replaceChildren(
        ...shown.map((a) => {
            const btn = document.createElement("button");
            btn.setAttribute("aria-current", String(a.key === active?.spec.key));
            const name = a.name || a.key;
            const meta = document.createElement("div");
            meta.append(text("strong", name), text("small", a.key + " · " + version(a.revision)));
            btn.append(text("span", Array.from(name)[0].toUpperCase(), "mini"), meta);
            btn.onclick = () =>
                task(async () => {
                    if (!(await mayLeave())) return;
                    await open(a.key);
                });
            return btn;
        }),
    );
    if (!shown.length) {
        const message = $("more").hidden
            ? "검색 결과가 없습니다."
            : "현재 목록에 없습니다. 더 보기로 다음 목록도 검색하세요.";
        $("agents").append(text("p", term ? message : "등록된 Agent가 없습니다."));
    }
}
const version = (v) => (v.length > 12 ? v.slice(0, 10) : "v" + v);
$("search").oninput = drawRows;
async function load(append = false) {
    const page = await request(
        "agents" + (append && after ? "?after=" + encodeURIComponent(after) : ""),
    );
    after = page.items.at(-1)?.key;
    pages = append ? pages + 1 : 1;
    rows = append
        ? [...new Map([...rows, ...page.items].map((item) => [item.key, item])).values()]
        : page.items;
    $("more").hidden = !page.more;
    drawRows();
}
async function refreshRows() {
    const count = pages;
    await load();
    for (let i = 1; i < count && !$("more").hidden; i++) await load(true);
}
const mayLeave = () =>
    !dirty ||
    (!active && original === source.value) ||
    confirm("편집을 종료할까요?", "저장하지 않은 변경 내용은 사라집니다.", "변경 취소");
$("more").onclick = () => task(() => load(true));
$("refresh").onclick = () =>
    task(async () => {
        if (!(await mayLeave())) return;
        await refreshRows();
        if (active) {
            try {
                await open(active.spec.key);
                return;
            } catch (err) {
                if (err.code !== "AGENT_NOT_FOUND") throw err;
            }
        }
        await first();
    });
function paint() {
    const raw = source.value;
    const parts = raw.split("\n");
    $("size").textContent =
        parts.length + "줄 · " + new TextEncoder().encode(raw).length.toLocaleString() + " bytes";
    const frag = document.createDocumentFragment();
    // Keep the textarea usable even when pasting very large or mostly empty input.
    const plain = parts.length > 5000 || raw.length > 262144;
    source.parentElement.classList.toggle("plain", plain);
    if (!plain)
        for (const line of parts) {
            const row = document.createElement("span");
            const m = line.match(/^(\s*(?:-\s+)?(?:[\w.-]+|"[^"]+")\s*:)(.*)$/);
            if (m) row.append(text("b", m[1]), text("i", m[2]));
            else if (line.trimStart().startsWith("#")) row.append(text("em", line));
            else row.append(line);
            frag.append(row);
        }
    $("paint").replaceChildren(frag);
    scrollCode();
}
function scrollCode() {
    $("paint").scrollTop = source.scrollTop;
}
source.onscroll = scrollCode;
// Account for platforms with non-overlay scrollbars.
new ResizeObserver(() => {
    $("paint").style.right = source.offsetWidth - source.clientWidth + "px";
    scrollCode();
}).observe(source);
const serialize = (spec) => serializeDefinition(spec, format);
function status(message, cls = "") {
    $("state").className = cls;
    $("state").textContent = message;
}
function summary(uses) {
    const root = $("summary");
    root.replaceChildren();
    if (!uses) {
        root.append(text("p", "정의를 검사하면 실제 사용 대상이 표시됩니다.", "note"));
        return;
    }
    for (const [name, values] of [
        ["모델", [uses.model.provider + " / " + uses.model.name]],
        ["도구", uses.tools],
        ["Skill", uses.skills],
        ["Toolset", uses.toolsets],
        ["연결 계정", Object.entries(uses.connections).map(([k, v]) => k + " · " + v)],
        ["하위 Agent", uses.subagents],
        ["추가 승인", uses.approval_required],
    ]) {
        if (!values.length && !["도구", "Skill", "Toolset"].includes(name)) continue;
        const group = text("div", "", name === "추가 승인" ? "field warn" : "field");
        group.append(text("small", name));
        for (const item of values) group.append(text("span", item, "badge"));
        if (!values.length) group.append(text("span", "없음", "note"));
        root.append(group);
    }
    root.append(text("p", "원격 목록과 계정은 실행 시 확정됩니다.", "note"));
}
function inventory() {
    const c = user.catalog || {};
    for (const [name, field, items] of [
        [
            "모델",
            "model",
            Object.entries(c.models || {}).map(([name, m]) => ({
                name,
                description: m.provider + " / " + m.name,
            })),
        ],
        ["도구", "tools", c.tools || []],
        ["Skill", "skills", c.skills || []],
        ["Toolset", "toolsets", c.toolsets || []],
    ]) {
        const group = document.createElement("details");
        group.append(text("summary", name + " · " + items.length));
        for (const item of items) {
            const row = text("p", item.name);
            if (user.edit) {
                const action = field === "model" ? "선택" : "추가";
                const pick = text("button", action, "pick");
                pick.setAttribute("aria-label", item.name + " " + action);
                pick.onclick = () =>
                    task(async () => {
                        const checked = await validate();
                        if (!checked) return;
                        const draft = checked.spec;
                        if (field === "model") draft.model = item.name;
                        else {
                            if (
                                draft[field].some(
                                    (v) => (typeof v === "string" ? v : v.use) === item.name,
                                )
                            ) {
                                notice("이미 선택한 항목입니다.");
                                return;
                            }
                            draft[field].push(item.name);
                        }
                        if (
                            dirty &&
                            !(await confirm(
                                "카탈로그에서 " + action + "할까요?",
                                item.name + " · 입력한 값은 유지하고 주석과 서식을 정리합니다.",
                                action,
                            ))
                        )
                            return;
                        source.value = serialize(draft);
                        edited();
                        await validate();
                    });
                row.prepend(pick);
            }
            if (item.description) row.append(text("small", item.description));
            for (const member of item.members || [])
                row.append(
                    text(
                        "small",
                        member.name + " · " + member.permission + " · " + member.description,
                    ),
                );
            if (item.approval) row.append(text("small", "읽기 승인 필요"));
            if (item.connector !== undefined)
                row.append(text("small", item.connector ? "사용자별 연결" : "공용 연결"));
            group.append(row);
        }
        if (!items.length) group.append(text("p", "등록된 항목이 없습니다.", "note"));
        $("catalog").append(group);
    }
}
async function validate() {
    const id = ++sequence;
    status("검사 중");
    try {
        const result = await request("check", "POST", source.value);
        if (id !== sequence) return;
        if (active && result.spec.key !== active.spec.key)
            throw new Error("키는 변경할 수 없습니다. 새 Agent로 등록하세요.");
        summary(result.uses);
        status("✓ 검사 통과", "good");
        return result;
    } catch (err) {
        if (id === sequence) {
            summary();
            status("수정 필요", "bad");
            throw err;
        }
    }
}
function edited() {
    sequence++;
    dirty = !active || source.value !== original;
    paint();
    summary();
    errors();
    notice();
    status("검사 전");
    sync();
}
source.oninput = edited;
function show(row, spec) {
    sequence++;
    active = row;
    latest = null;
    revisions = [];
    tab = "editor";
    const name = row ? spec.name || spec.key : "새 Agent";
    $("key").textContent = row ? spec.key : "새 정의";
    $("symbol").textContent = row ? Array.from(name)[0].toUpperCase() : "+";
    $("title").textContent = name;
    $("subtitle").textContent =
        spec.description ||
        (row ? "저장된 정의를 확인하고 관리하세요." : "등록할 키와 지침을 작성하세요.");
    $("version").hidden = !row;
    $("version").textContent = row ? version(row.revision) : "";
    $("version").title = row?.revision || "";
    $("output").textContent = "";
    $("message").value = "";
    original = serialize(spec);
    source.value = original;
    source.scrollTop = source.scrollLeft = 0;
    dirty = false;
    paint();
    summary();
    drawRows();
    sync();
    menu(false);
}
function include(row) {
    const item = { key: row.spec.key, name: row.spec.name, revision: row.revision };
    const index = rows.findIndex((r) => r.key === item.key);
    if (index < 0) rows.push(item);
    else rows[index] = item;
    drawRows();
}
async function open(key) {
    const row = await request("agent" + target(key));
    include(row);
    show(row, row.spec);
    await validate();
}
function create() {
    const model = Object.keys(user.catalog?.models || {})[0] || { provider: "", name: "" };
    show(null, {
        key: "new-agent",
        name: "새 Agent",
        model,
        instructions: "사용자의 요청에 정확하고 간결하게 답합니다.",
        max_steps: 5,
    });
    dirty = true;
    status("검사 전");
    sync();
}
$("new").onclick = () =>
    task(async () => {
        if (await mayLeave()) create();
    });
$("check").onclick = () => task(validate);
$("copy").onclick = () =>
    task(async () => {
        await navigator.clipboard.writeText(source.value);
        notice("정의를 복사했습니다.");
    });
$("format").onchange = () =>
    task(async () => {
        const next = $("format").value;
        $("format").value = format;
        const result = await validate();
        if (
            !result ||
            (dirty &&
                !(await confirm(
                    "입력 형식을 변환할까요?",
                    "값은 유지되며 주석과 원문 서식은 사라집니다.",
                    "변환",
                )))
        )
            return;
        format = next;
        $("format").value = format;
        if (active) original = serialize(active.spec);
        source.value = serialize(result.spec);
        paint();
        dirty = !active || source.value !== original;
    });
function diff(id, a, b) {
    const root = $(id);
    root.replaceChildren();
    const left = compact(a || {}),
        right = compact(b || {});
    for (const key of new Set([...Object.keys(left), ...Object.keys(right)])) {
        if (JSON.stringify(left[key]) === JSON.stringify(right[key])) continue;
        const field = text("div", "", "diff-field"),
            values = text("div", "", "values");
        const labels =
            id === "conflict-diff"
                ? ["최신 게시본 · " + version(latest.revision), "내 초안"]
                : ["비교 기준", "비교 대상"];
        for (const [i, v] of [left[key], right[key]].entries()) {
            const cell = document.createElement("pre");
            cell.append(
                text("small", labels[i]),
                typeof v === "string" ? v : (JSON.stringify(v, null, 2) ?? "—"),
            );
            values.append(cell);
        }
        field.append(text("strong", key), values);
        root.append(field);
    }
    if (!root.childNodes.length) root.append(text("p", "변경된 필드가 없습니다.", "note"));
}
async function conflict(err, spec) {
    if (err.code === "AGENT_REVISION_CONFLICT" && active) {
        latest = await request("agent" + target(active.spec.key));
        include(latest);
        diff("conflict-diff", latest.spec, spec);
        $("conflict").hidden = false;
        tab = "editor";
        $("conflict").scrollIntoView({ block: "nearest" });
    }
    throw err;
}
$("save").onclick = () =>
    task(async () => {
        const result = await validate();
        if (!result) return;
        const name = result.spec.key;
        if (
            !(await confirm(
                active ? "변경 사항을 저장할까요?" : "Agent를 등록할까요?",
                name + " · 다음 실행부터 이 정의가 적용됩니다.",
                "저장",
            ))
        )
            return;
        let row;
        try {
            row = await request(
                active ? "agent" + target(name) : "agents",
                active ? "PUT" : "POST",
                source.value,
                active?.revision,
            );
        } catch (err) {
            return conflict(err, result.spec);
        }
        show(row, row.spec);
        summary(result.uses);
        status("✓ 검사 통과", "good");
        $("search").value = "";
        await refreshRows();
        include(row);
        notice(name + " · " + version(row.revision) + " 저장 완료");
    });
$("rebase").onclick = () =>
    task(async () => {
        if (
            !(await confirm(
                "기준을 최신 버전으로 바꿀까요?",
                "초안은 그대로 남습니다. 최신 변경을 직접 반영한 후 저장하세요.",
                "기준 갱신",
            ))
        )
            return;
        const draft = source.value;
        show(latest, latest.spec);
        source.value = draft;
        edited();
        notice("최신 버전을 기준으로 편집 중입니다.");
    });
$("discard").onclick = () =>
    task(async () => {
        if (!(await confirm("초안을 버릴까요?", "최신 게시본으로 교체합니다.", "교체"))) return;
        show(latest, latest.spec);
        await validate();
    });
$("remove").onclick = () =>
    task(async () => {
        const key = active.spec.key;
        if (
            !(await confirm(
                "Agent를 삭제할까요?",
                key + " · 이 키는 다시 사용할 수 없습니다. 삭제 기록은 유지됩니다.",
                "삭제",
                key,
            ))
        )
            return;
        try {
            await request("agent" + target(key), "DELETE", undefined, active.revision);
        } catch (err) {
            return conflict(err, active.spec);
        }
        show(null, {});
        $("search").value = "";
        await refreshRows();
        await first();
        notice(key + " 삭제 완료");
    });
const selected = () => revisions[Number($("compare").value)];
function compare() {
    diff("diff", revisions[Number($("base").value)]?.spec, selected()?.spec);
    sync();
}
async function history(more = false) {
    const page = await request(
        "history" +
            target(active.spec.key) +
            (more ? "&before=" + encodeURIComponent(revisions.at(-1).revision) : ""),
    );
    revisions = more ? [...revisions, ...page.items] : page.items;
    $("older").hidden = !page.more;
    for (const id of ["base", "compare"]) {
        const sel = $(id),
            previous = sel.value;
        sel.replaceChildren(
            ...revisions.map(
                (r, i) =>
                    new Option(
                        version(r.revision) +
                            " · " +
                            r.changed_by +
                            " · " +
                            new Date(r.changed_at).toLocaleString("ko-KR"),
                        String(i),
                    ),
            ),
        );
        sel.value = more ? previous : String(id === "compare" && revisions.length > 1 ? 1 : 0);
        sel.disabled = !revisions.length;
    }
    compare();
}
$("compare").onchange = $("base").onchange = compare;
$("older").onclick = () => task(() => history(true));
$("restore").onclick = () =>
    task(async () => {
        if (!(await mayLeave())) return;
        tab = "editor";
        source.value = serialize(selected().spec);
        edited();
        notice("이력에서 가져왔습니다. 검사 후 저장하세요.");
    });
for (const button of buttons)
    button.onclick = () =>
        task(async () => {
            const next = button.dataset.tab;
            if (next === "test" && (dirty || latest))
                throw new Error("편집 내용을 먼저 저장하거나 취소하세요.");
            if (next === "history") await history();
            tab = next;
        });
$("run").onclick = () =>
    task(async () => {
        const value = $("message").value.trim();
        if (!value) throw new Error("메시지를 입력하세요.");
        if (new TextEncoder().encode(value).length > 8192)
            throw new Error("테스트 메시지는 8 KiB 이하여야 합니다.");
        if (
            !(await confirm(
                "테스트를 실행할까요?",
                active.spec.key +
                    " · " +
                    version(active.revision) +
                    " 게시본을 앱의 실행기로 보냅니다.",
                "실행",
            ))
        )
            return;
        $("output").textContent = "실행 중…";
        try {
            const r = await request(
                "test" + target(active.spec.key),
                "POST",
                value,
                active.revision,
            );
            $("output").textContent = r.text;
        } catch (err) {
            $("output").textContent = "";
            throw err;
        }
    });
async function first() {
    if (rows.length) await open(rows[0].key);
    else if (user.edit) create();
    else {
        show(null, {});
        $("title").textContent = "Agent 관리";
        $("subtitle").textContent = "열람할 수 있는 Agent가 없습니다.";
        $("key").textContent = "";
        $("editor").hidden = true;
    }
}
task(async () => {
    user = await request("context");
    if (user.scope) {
        $("scope").textContent = $("scope").title = user.scope;
        document.title = user.scope + " · StoneTread";
    }
    $("author").textContent = user.author;
    $("avatar").textContent = Array.from(user.author)[0].toUpperCase();
    $("rights").textContent = user.edit ? "편집 권한" : "읽기 전용";
    inventory();
    await load();
    await first();
});
