import { compact, serializeDefinition } from "./format.mjs";
import { agentForm } from "./form.mjs";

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
let form,
    synced = true;
const editing = () => tab === "editor" || tab === "code";
const filename = () => {
    const key = synced ? form.current()?.key : active?.spec.key;
    $("filename").textContent = (key || "agent") + "." + format.toLowerCase();
};
const mobile = matchMedia("(max-width: 760px)");
const codes = {
    UNAUTHORIZED: "로그인이 필요합니다. 앱에서 다시 로그인하세요.",
    FORBIDDEN: "이 작업을 수행할 권한이 없습니다.",
    AGENT_ALREADY_EXISTS: "이미 등록됐거나 삭제된 키입니다. 다른 키를 사용하세요.",
    AGENT_NOT_FOUND: "삭제됐거나 찾을 수 없는 에이전트입니다.",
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
    const labels = {
        key: "에이전트 키",
        name: "표시 이름",
        instructions: "지침",
        model: "모델",
        description: "설명",
        tools: "도구",
        toolsets: "도구 모음",
        skills: "스킬",
        subagents: "하위 에이전트",
        max_steps: "최대 단계 수",
        max_tool_calls: "최대 도구 호출 수",
    };
    const msgs = {
        "invalid agent key": "공백 없는 영문, 숫자, 기호로 128자 이내의 키를 입력하세요.",
        "empty display name": "표시 이름을 입력하거나 비워 두세요.",
        "empty instructions": "지침을 입력하세요.",
        "use an alias or {provider, name}": "목록에서 모델을 선택하거나 직접 입력하세요.",
        "supply a delegation description": "위임할 일을 입력하세요.",
        "use 1s to 24h": "제한 시간은 1초에서 24시간 사이로 입력하세요. 예를 들어 5m은 5분입니다.",
        "maximum 1024 characters": "1,024자 이내로 입력하세요.",
        "invalid connection ID": "연결 ID를 확인하세요.",
    };
    el.hidden = !err?.issues?.length;
    $("fields")
        .querySelectorAll("[aria-invalid]")
        .forEach((e) => e.removeAttribute("aria-invalid"));
    el.replaceChildren(
        ...(err?.issues ?? []).map(({ path, message }) => {
            const [base, index] = path.split(/[.\[]/);
            let item;
            if (["tools", "toolsets", "skills", "subagents"].includes(base)) {
                item = $(base + "-list").children[parseInt(index, 10)];
                if (item) item.querySelector("details").open = true;
            } else {
                const id =
                    { "model.name": "model-name", "model.provider": "provider" }[path] ||
                    (base === "params" ? index : base);
                if (
                    [
                        "key",
                        "name",
                        "description",
                        "model",
                        "instructions",
                        "provider",
                        "model-name",
                        "temperature",
                        "top_p",
                        "max_tokens",
                        "thinking",
                        "max_steps",
                        "max_tool_calls",
                    ].includes(id)
                )
                    item = $(id);
            }
            if (item && tab === "editor") item.setAttribute("aria-invalid", "true");
            const caption =
                tab === "editor"
                    ? item?.querySelector("strong")?.textContent ||
                      (Object.hasOwn(labels, base) ? labels[base] : path)
                    : path;
            return text(
                "p",
                caption + " · " + (Object.hasOwn(msgs, message) ? msgs[message] : message),
            );
        }),
    );
}
function report(err) {
    notice(codes[err.code] || err.message || "요청을 처리하지 못했습니다.", true);
    errors(err);
    $("notice").scrollIntoView({ block: "nearest" });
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
    const visible = open && mobile.matches;
    document.body.classList.toggle("open", visible);
    $("menu").setAttribute("aria-expanded", String(visible));
    $("shade").hidden = !visible;
    document.querySelector("main").inert = visible;
    document.querySelector(".top").inert = visible;
    if (visible) $("search").focus();
}
function closeMenu() {
    menu(false);
    $("menu").focus();
}
$("menu").onclick = () => menu(true);
$("close-menu").onclick = $("shade").onclick = closeMenu;
mobile.onchange = () => menu(false);
function expand(wide) {
    $("expand").setAttribute("aria-pressed", String(wide));
    const label = wide ? "편집기 원래 크기로" : "편집기 넓게 보기";
    $("expand").title = label;
    $("expand").setAttribute("aria-label", label);
    document.body.classList.toggle("wide", wide);
}
$("expand").onclick = () => expand(!document.body.classList.contains("wide"));
document.addEventListener("pointerdown", (e) => {
    if (!$("options").contains(e.target)) $("options").open = false;
});
document.addEventListener("keydown", (e) => {
    if (document.querySelector("dialog[open]")) return;
    if (e.key === "Escape") {
        if ($("options").open) {
            $("options").open = false;
            $("options").querySelector("summary").focus();
        } else if (document.body.classList.contains("open")) closeMenu();
        else expand(false);
    }
    if (
        e.key === "/" &&
        !e.metaKey &&
        !e.ctrlKey &&
        !e.altKey &&
        !e.target.matches("input, textarea, select, [contenteditable]")
    ) {
        e.preventDefault();
        if (mobile.matches) menu(true);
        $("search").focus();
    }
    if ((e.ctrlKey || e.metaKey) && editing() && !document.body.classList.contains("open")) {
        const action =
            e.key.toLowerCase() === "s" ? $("save") : e.key === "Enter" ? $("check") : null;
        if (!action) return;
        e.preventDefault();
        if (!$("editing").hidden && !action.hidden && !action.disabled) action.click();
    }
});
window.addEventListener("beforeunload", (e) => {
    if (dirty) {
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
        $("accept").classList.toggle("destroy", !!key);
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
    const empty = !active && !user.edit;
    $("empty").hidden = !empty;
    document.querySelector(".navigation").hidden = empty;
    $("editing").hidden = empty || !editing();
    $("new").hidden = !user.edit;
    $("save").hidden = !user.edit;
    $("remove").hidden = !active || !user.delete || user.protected.includes(active.spec.key);
    $("remove").disabled = pending || dirty;
    $("reset").hidden = !user.edit || !active;
    $("reset").disabled = pending || !dirty || !!latest;
    $("options").hidden = $("remove").hidden && $("reset").hidden;
    if (!pending && tab !== "code") expand(false);
    $("save").disabled = pending || !dirty || !!latest;
    $("save").textContent = active ? "저장" : "등록";
    $("new").disabled = $("refresh").disabled = $("more").disabled = pending;
    $("check").disabled = pending;
    $("format").disabled = pending;
    $("fields").inert = pending;
    $("fields").disabled = !user.edit;
    $("tune").hidden = !user.edit;
    source.readOnly = !user.edit || pending;
    $("rebase").disabled = $("discard").disabled = pending;
    $("dirty").hidden = !dirty;
    $("undo-code").hidden = synced || !user.edit;
    $("undo-code").disabled = pending;
    $("restore").hidden = $("restore-note").hidden = !user.edit || revisions.length < 2;
    $("restore").disabled =
        pending || !selected()?.spec || selected()?.revision === active?.revision;
    $("run").disabled = pending || dirty || !!latest;
    $("older").disabled = pending;
    $("conflict").hidden = !latest || !editing();
    $("state").hidden = !editing() || !$("state").textContent;
    for (const button of buttons) {
        const name = button.dataset.tab;
        button.hidden = !["editor", "code"].includes(name) && (!active || !user[name]);
        button.disabled = pending || (!active && !user.edit);
        button.setAttribute("aria-pressed", String(tab === name));
        $(name).hidden = tab !== name || (!active && !user.edit);
    }
}
async function task(fn) {
    if (pending) return;
    pending = true;
    $("options").open = false;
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
            meta.append(text("strong", name), text("small", a.key));
            btn.append(meta, text("span", version(a.revision), "row-version"));
            btn.title = name + " · " + a.key;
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
        $("agents").append(text("p", term ? message : "등록된 에이전트가 없습니다."));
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
    form?.refreshAgents();
    drawRows();
}
async function refreshRows() {
    const count = pages;
    await load();
    for (let i = 1; i < count && !$("more").hidden; i++) await load(true);
}
const mayLeave = () =>
    !dirty || confirm("편집을 종료할까요?", "저장하지 않은 변경 내용은 사라집니다.", "변경 취소");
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
    $("state").className = "status " + cls;
    $("state").textContent = message;
    $("state").disabled = cls !== "good";
    $("state").title = cls === "good" ? "실행 구성 보기" : "";
}
function summary(uses) {
    const root = $("summary");
    root.replaceChildren();
    if (!uses) {
        root.append(text("p", "정의를 검사하면 실제 사용 대상이 표시됩니다.", "note"));
        return;
    }
    const sets = uses.toolsets.map((name) => {
        const members = uses.members[name];
        if (members === null) return name + " · 허용된 전체";
        if (members?.length === 0) return name + " · 선택 없음";
        return name;
    });
    for (const [name, values] of [
        ["모델", [uses.model.provider + " / " + uses.model.name]],
        ["도구", uses.tools],
        [
            "스킬",
            uses.skills.map((name) =>
                uses.preloaded_skills.includes(name) ? name + " · 미리 읽기" : name,
            ),
        ],
        ["도구 모음", sets],
        ["연결 계정", Object.entries(uses.connections).map(([k, v]) => k + " · " + v)],
        ["하위 에이전트", uses.subagents],
        ["추가 승인", uses.approval_required],
    ]) {
        if (!values.length) continue;
        const group = text("div", "", name === "추가 승인" ? "field warn" : "field");
        group.append(text("small", name));
        for (const item of values) group.append(text("span", item, "badge"));
        root.append(group);
    }
    if (sets.length) root.append(text("p", "원격 목록과 계정은 실행 시 확정됩니다.", "note"));
}
function inspect() {
    $("checked").replaceChildren(...Array.from($("summary").children, (el) => el.cloneNode(true)));
    $("result").showModal();
}
$("state").onclick = inspect;
$("close-result").onclick = () => $("result").close();

function assertNumbers() {
    if (!synced || !user.edit) return;
    const invalid = $("fields").querySelector('input[type="number"]:invalid');
    if (invalid)
        throw {
            code: "INVALID_ARGUMENT",
            issues: [{ path: invalid.id, message: "입력 범위와 숫자 형식을 확인하세요." }],
        };
}
async function readDraft() {
    assertNumbers();
    if (synced) return form.current();
    const spec = await request("parse", "POST", source.value);
    if (active && spec.key !== active.spec.key)
        throw new Error("키를 바꾸려면 새 에이전트를 만드세요.");
    return spec;
}
async function validate() {
    const id = ++sequence;
    status("검사 중");
    try {
        assertNumbers();
        const result = await request("check", "POST", source.value);
        if (id !== sequence) return;
        if (active && result.spec.key !== active.spec.key)
            throw new Error("키는 변경할 수 없습니다. 새 에이전트로 등록하세요.");
        summary(result.uses);
        status("검사 통과", "good");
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
    dirty =
        source.value !== original || !!$("fields").querySelector('input[type="number"]:invalid');
    if (tab === "code") paint();
    summary();
    errors();
    notice();
    status("검사 전");
    sync();
}
source.oninput = () => {
    synced = false;
    edited();
};
function fromForm(value) {
    source.value = serialize(value);
    synced = true;
    filename();
    edited();
}
const customSource = () => !synced || source.value !== serialize(form.current());
function setDraft(spec, raw = serialize(spec), keepSelection = false) {
    form.load(spec, !!active, keepSelection);
    synced = true;
    source.value = raw;
    source.scrollTop = source.scrollLeft = 0;
    filename();
    if (tab === "code") paint();
}
function show(row, spec, next = "editor") {
    sequence++;
    active = row;
    latest = null;
    revisions = [];
    tab = next;
    $("title").textContent = $("title").title = row ? spec.name || spec.key : "새 에이전트";
    $("version").hidden = !row;
    $("version").textContent = row ? version(row.revision) : "";
    $("version").title = row?.revision || "";
    $("test-version").textContent = row ? spec.key + " · " + version(row.revision) + " 저장본" : "";
    $("output").textContent = "";
    $("message").value = "";
    original = serialize(spec);
    setDraft(spec, original);
    dirty = false;
    status("");
    summary();
    drawRows();
    sync();
    menu(false);
    window.scrollTo(0, 0);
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
    show(null, form.template());
    status("검사 전");
    sync();
}
$("new").onclick = async () => {
    await task(async () => {
        if (await mayLeave()) create();
    });
    if (!active && tab === "editor" && !dirty) $("key").focus();
};
$("reset").onclick = () =>
    task(async () => {
        if (
            !(await confirm(
                "저장본으로 되돌릴까요?",
                "저장하지 않은 변경 사항이 사라집니다.",
                "되돌리기",
            ))
        )
            return;
        show(active, active.spec, tab);
        await validate();
    });
$("check").onclick = () =>
    task(async () => {
        if (await validate()) inspect();
    });
$("undo-code").onclick = () =>
    task(async () => {
        if (
            !(await confirm(
                "코드 변경을 취소할까요?",
                "마지막 폼의 값으로 돌아갑니다.",
                "되돌리기",
            ))
        )
            return;
        tab = "editor";
        fromForm(form.current());
    });
$("copy").onclick = () =>
    task(async () => {
        await navigator.clipboard.writeText(source.value);
        notice("정의를 복사했습니다.");
    });
$("format").onchange = () =>
    task(async () => {
        const next = $("format").value;
        $("format").value = format;
        const spec = await readDraft();
        if (
            customSource() &&
            !(await confirm(
                "입력 형식을 변환할까요?",
                "값은 유지되며 주석과 원문 서식은 사라집니다.",
                "변환",
            ))
        )
            return;
        format = next;
        $("format").value = format;
        original = serialize(active?.spec ?? form.template());
        setDraft(spec, serialize(spec), true);
        dirty = source.value !== original;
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
                active ? "변경 사항을 저장할까요?" : "에이전트를 등록할까요?",
                name +
                    " · 다음 실행부터 적용됩니다." +
                    (customSource() && format === "YAML"
                        ? " YAML 주석과 서식은 저장되지 않습니다."
                        : ""),
                active ? "저장" : "등록",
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
        show(row, row.spec, tab);
        summary(result.uses);
        status("검사 통과", "good");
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
        const value = await readDraft();
        show(latest, latest.spec, tab);
        setDraft(value, draft);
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
                "에이전트를 삭제할까요?",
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
        setDraft(selected().spec);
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
            if (next === "code") {
                assertNumbers();
                paint();
            }
            if (next === "editor" && !synced) {
                const value = await readDraft();
                form.load(value, !!active, true);
                synced = true;
                filename();
                if (dirty && source.value !== serialize(value))
                    notice("폼에서 값을 수정하면 원문의 주석과 서식이 정리됩니다.");
            }
            tab = next;
            window.scrollTo(0, 0);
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
        $("title").textContent = $("title").title = "에이전트 관리";
    }
}
task(async () => {
    user = await request("context");
    if (user.scope) {
        document.querySelector(".scope").hidden = false;
        $("scope").textContent = $("scope").title = user.scope;
        document.title = user.scope + " · StoneTread";
    }
    $("author").textContent = user.author;
    document.querySelector(".identity").hidden = false;
    $("rights").textContent = user.edit ? "편집 권한" : "읽기 전용";
    $("mobile-author").textContent = user.author + " · " + $("rights").textContent;
    $("advanced").onclick = () => document.querySelector('[data-tab="code"]').click();
    form = agentForm(
        user,
        () => rows,
        fromForm,
        () => load(true),
    );
    await load();
    await first();
});
