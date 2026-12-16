// The form edits an SDK record. It never reconstructs a definition from visible controls.
import { compact } from "./format.mjs";

export const refName = (item) => (typeof item === "string" ? item : (item.use ?? item.key));

const names = { tools: "도구", skills: "스킬", toolsets: "도구 모음", subagents: "하위 에이전트" };
const $ = (id) => document.getElementById(id);
function element(tag, content, css) {
    const el = document.createElement(tag);
    if (content) el.textContent = content;
    if (css) el.className = css;
    return el;
}

// Keep the order and options of retained entries. Re-selecting an entry in
// the same draft must not silently drop its approval, member or account restrictions.
export function selection(field, previous, chosen, removed) {
    const keep = [];
    const additions = new Set(chosen);
    for (const ref of previous) {
        const key = refName(ref);
        if (chosen.has(key)) {
            keep.push(ref);
            additions.delete(key);
        } else removed.set(key, ref);
    }
    for (const key of additions) {
        keep.push(removed.get(key) ?? (field === "subagents" ? { key } : key));
    }
    return keep;
}

export function withOption(ref, key, value) {
    const next = typeof ref === "string" ? { use: ref } : { ...ref };
    if (value === undefined) delete next[key];
    else next[key] = value;
    return next.use && Object.keys(next).length === 1 ? next.use : next;
}

function description(item) {
    if (!item) return "";
    if (item.members) {
        if (item.members.length === 1 && item.members[0].name === item.name)
            return item.members[0].description;
        return item.members.map((m) => m.name).join(", ");
    }
    if (item.connector !== undefined) return item.connector ? "사용자별 연결" : "공용 연결";
    return item.description;
}

function extraInfo(item) {
    if (!item) return [];
    const details = [];
    if (item.approval) details.push("지침을 읽을 때 승인 필요");
    const enabled = [...(item.tools || []), ...(item.toolsets || [])];
    if (enabled.length) details.push("연결된 도구 · " + enabled.join(", "));
    for (const tool of item.members || []) {
        if (tool.permission && tool.permission !== "Open")
            details.push(tool.name + " · " + tool.permission);
    }
    return details;
}

function itemTitle(item, name) {
    const title = element("span", "", "item-title");
    title.append(element("strong", name));
    const desc = description(item);
    if (desc) title.append(element("small", desc));
    return title;
}

function checkbox(title, checked, update) {
    const label = element("label", "", "checkbox");
    const input = element("input");
    input.type = "checkbox";
    input.checked = checked;
    input.onchange = () => update(input.checked);
    label.append(input, title);
    return label;
}

function fieldInput(title, value, placeholder, update) {
    const label = element("label", title);
    const input = element("input");
    input.value = value ?? "";
    input.spellcheck = false;
    input.placeholder = placeholder;
    input.autocomplete = "off";
    input.oninput = () => update(input.value);
    label.append(input);
    return label;
}

// The SDK interprets a missing tools selector as all permitted members. []
// explicitly enables none, including while the user is editing the list.
function connectionOptions(box, ref, item, update) {
    if (item?.connector || ref.account !== undefined) {
        box.append(
            fieldInput("연결 ID", ref.account, "실행할 때 선택", (s) =>
                update("account", s || undefined),
            ),
        );
    }
    const label = element("label", "도구 범위");
    const mode = element("select");
    mode.append(
        new Option("연결에서 허용한 모든 도구", "all"),
        new Option("지정한 도구만", "some"),
    );
    mode.value = ref.tools === undefined ? "all" : "some";
    const members = () =>
        list
            .querySelector("input")
            .value.split(",")
            .map((s) => s.trim())
            .filter(Boolean);
    const list = fieldInput("허용할 도구 이름", ref.tools?.join(", "), "쉼표로 구분", () =>
        update("tools", members()),
    );
    list.append(element("small", "비워 두면 어떤 도구도 허용하지 않습니다."));
    list.hidden = mode.value === "all";
    mode.onchange = () => {
        list.hidden = mode.value === "all";
        update("tools", list.hidden ? undefined : members());
    };
    label.append(mode);
    box.append(label, list);
}

function referenceOptions(box, field, ref, item, update) {
    for (const detail of extraInfo(item)) box.append(element("small", detail));
    if (field === "subagents") {
        box.append(
            fieldInput("위임할 일", ref.description, "대상 에이전트의 설명 사용", (v) =>
                update("description", v || undefined),
            ),
            fieldInput("제한 시간", ref.timeout, "예: 30s, 5m", (v) =>
                update("timeout", v || undefined),
            ),
            checkbox("현재 대화도 함께 전달", ref.context === "conversation", (on) =>
                update("context", on ? "conversation" : "task"),
            ),
        );
    } else if (field === "skills") {
        box.append(
            checkbox("실행 시작 시 미리 읽기", !!ref.preload, (on) =>
                update("preload", on || undefined),
            ),
        );
    } else {
        if (field === "toolsets") connectionOptions(box, ref, item, update);
        box.append(
            checkbox("호출 전 추가 승인 요청", !!ref.approval, (on) =>
                update("approval", on || undefined),
            ),
        );
    }
}

function flags(ref) {
    const labels = [];
    if (ref.preload) labels.push("미리 읽기");
    if (ref.account) labels.push(ref.account);
    if (ref.tools) labels.push("도구 " + ref.tools.length + "개");
    if (ref.approval) labels.push("추가 승인");
    if (ref.context === "conversation") labels.push("대화 전달");
    if (ref.timeout) labels.push(ref.timeout);
    return labels.join(" · ");
}

function picker(field, candidates, selected, apply, loadMore) {
    const dialog = $("picker");
    $("picker-title").textContent = names[field] + " 선택";
    const filter = $("filter");
    const choices = $("choices");
    const count = () => {
        $("pick-count").textContent = selected.size + "개 선택";
    };
    const empty = element("p", "검색 결과가 없습니다.", "note");
    let options = [];
    function render() {
        options = candidates().map((item) => {
            const label = element("label", "", "choice");
            const check = element("input");
            check.type = "checkbox";
            check.checked = selected.has(item.name);
            check.setAttribute("aria-label", item.name);
            check.onchange = () => {
                if (check.checked) selected.add(item.name);
                else selected.delete(item.name);
                count();
            };
            const title = itemTitle(item, item.name);
            for (const info of extraInfo(item)) title.append(element("small", info));
            label.append(check, title);
            return label;
        });
        choices.replaceChildren(...options, empty);
        $("picker-more").hidden = field !== "subagents" || $("more").hidden;
    }
    render();
    $("picker-error").hidden = true;
    const more = $("picker-more");
    more.disabled = false;
    more.onclick = async function nextPage() {
        more.disabled = true;
        try {
            await loadMore();
            if (dialog.open && more.onclick === nextPage) {
                render();
                filter.oninput();
            }
        } catch {
            if (!dialog.open || more.onclick !== nextPage) return;
            $("picker-error").hidden = false;
            $("picker-error").textContent = "목록을 불러오지 못했습니다. 잠시 후 다시 시도하세요.";
        } finally {
            if (more.onclick === nextPage) more.disabled = false;
        }
    };
    filter.value = "";
    filter.oninput = () => {
        const term = filter.value.trim().toLowerCase();
        let matches = 0;
        for (const option of options) {
            option.hidden = !option.textContent.toLowerCase().includes(term);
            if (!option.hidden) matches++;
        }
        empty.hidden = matches > 0;
    };
    filter.oninput();
    count();
    $("cancel-picker").onclick = $("close-picker").onclick = () => dialog.close();
    $("apply").onclick = () => {
        dialog.close();
        apply(selected);
    };
    dialog.showModal();
    choices.scrollTop = 0;
    filter.focus();
}

const parameters = ["temperature", "top_p", "max_tokens", "thinking"];
const dimensions = ["max_steps", "max_tool_calls"];
const direct = ":direct"; // A colon cannot occur in a model alias.
export function blankDefinition(models) {
    const aliases = Object.keys(models || {});
    const model = !aliases.length
        ? { provider: "", name: "" }
        : aliases.length === 1
          ? aliases[0]
          : "";
    return { key: "", model, instructions: "", max_steps: 5 };
}
export function agentForm(user, getRows, onEdit, loadMore) {
    const catalog = user.catalog || {};
    const models = Object.entries(catalog.models || {});
    const model = $("model");
    const removed = new Map();
    let spec;
    const edited = () => onEdit(spec);
    const candidates = (group) =>
        group === "subagents"
            ? getRows()
                  .filter((row) => row.key !== spec.key)
                  .map((row) => ({ name: row.key, description: row.name }))
            : catalog[group] || [];

    function setRefs(group, next) {
        const previous = spec[group] || [];
        if (previous.length === next.size && previous.every((r) => next.has(refName(r)))) return;
        spec[group] = selection(group, previous, next, removed.get(group));
        draw(group);
        if (group === "subagents" || group === "toolsets") {
            const old = new Set(previous.map(refName));
            const items = $(group + "-list").querySelectorAll("details");
            spec[group].forEach((ref, i) => {
                if (!old.has(refName(ref))) items[i].open = true;
            });
        }
        edited();
    }
    function choose(group) {
        const selected = new Set((spec[group] || []).map(refName));
        picker(
            group,
            () => candidates(group),
            selected,
            (next) => setRefs(group, next),
            loadMore,
        );
    }
    function draw(group) {
        const refs = spec[group] || [];
        const list = $(group + "-list");
        const choices = new Map(candidates(group).map((item) => [item.name, item]));
        const trigger = document.querySelector('[data-choose="' + group + '"]');
        trigger.hidden = !user.edit || !choices.size;
        $(group + "-count").textContent = refs.length ? String(refs.length) : "";
        const section = $("group-" + group);
        section.hidden = !choices.size && !refs.length;
        list.replaceChildren();
        section.classList.toggle("empty", !refs.length);
        trigger.querySelector("span").textContent = refs.length ? "선택" : names[group] + " 선택";
        trigger.dataset.available =
            group === "subagents" && !$("more").hidden
                ? choices.size + "개 이상"
                : choices.size + "개";
        if (!refs.length && !user.edit) section.hidden = true;
        $("no-catalog").hidden = ["tools", "skills", "toolsets"].some(
            (g) => !$("group-" + g).hidden,
        );
        $("no-catalog").textContent = user.edit
            ? "앱의 Catalog에 도구와 스킬을 등록하면 여기서 선택할 수 있습니다."
            : "선택된 도구와 스킬이 없습니다.";
        refs.forEach((ref, index) => {
            const name = refName(ref);
            const item = choices.get(name);
            const row = element("div", "", "ref");
            const details = element("details");
            const summary = element("summary");
            const title = itemTitle(item, name);
            const state = element("small", flags(ref), "flags");
            title.append(state);
            if (!item && group !== "subagents")
                title.append(element("small", "현재 카탈로그에 없는 항목입니다.", "missing"));
            summary.append(title);
            const controls = element("div", "", "ref-options");
            referenceOptions(controls, group, ref, item, (field, value) => {
                refs[index] = withOption(refs[index], field, value);
                state.textContent = flags(refs[index]);
                edited();
            });
            details.append(summary, controls);
            row.append(details);
            if (user.edit) {
                const remove = element("button", "", "icon remove-ref");
                remove.type = "button";
                remove.title = name + " 제외";
                remove.setAttribute("aria-label", remove.title);
                remove.append($("close-picker").firstElementChild.cloneNode(true));
                remove.onclick = () => {
                    const chosen = new Set(refs.map(refName));
                    chosen.delete(name);
                    setRefs(group, chosen);
                    trigger.focus();
                };
                row.append(remove);
            }
            list.append(row);
        });
    }
    function params(open) {
        $("params").hidden = !open;
        $("tune").setAttribute("aria-expanded", String(open));
    }
    $("tune").onclick = () => params($("params").hidden);
    for (const button of document.querySelectorAll("[data-choose]")) {
        button.onclick = () => choose(button.dataset.choose);
    }
    for (const key of ["key", "name", "description", "instructions"]) {
        $(key).oninput = () => {
            const value = $(key).value;
            if (!value && ["name", "description"].includes(key)) delete spec[key];
            else spec[key] = value;
            if (key === "key") draw("subagents");
            edited();
        };
    }
    function namedModel() {
        return { provider: $("provider").value, name: $("model-name").value };
    }
    model.onchange = () => {
        $("named").hidden = model.value !== direct;
        spec.model = model.value === direct ? namedModel() : model.value;
        edited();
    };
    $("provider").oninput = $("model-name").oninput = () => {
        spec.model = namedModel();
        edited();
    };
    for (const key of [...parameters, ...dimensions]) {
        const input = $(key);
        input.oninput = () => {
            const parent = parameters.includes(key) ? (spec.params ??= {}) : spec;
            if (input.value === "") delete parent[key];
            else if (key === "thinking") parent[key] = input.value === "true";
            else parent[key] = input.valueAsNumber;
            edited();
        };
    }
    function load(value, existing, keepSelection = false) {
        spec = structuredClone(compact(value));
        $("key").readOnly = existing;
        for (const key of ["key", "name", "description", "instructions", ...dimensions])
            $(key).value = spec[key] ?? "";
        for (const key of parameters) $(key).value = spec.params?.[key] ?? "";
        params(!!spec.params);
        const alias = typeof spec.model === "string";
        model.replaceChildren(
            ...models.map(
                ([key, m]) => new Option(key + "  ·  " + m.provider + " / " + m.name, key),
            ),
        );
        if (alias && spec.model && !Object.hasOwn(catalog.models || {}, spec.model)) {
            model.add(new Option(spec.model + "  ·  미등록", spec.model));
        }
        if (models.length) model.add(new Option("모델 선택", ""), 0);
        model.add(new Option("직접 입력", direct));
        model.value = alias ? spec.model : direct;
        $("named").hidden = model.value !== direct;
        $("provider").value = spec.model?.provider ?? "";
        $("model-name").value = spec.model?.name ?? "";
        for (const group of Object.keys(names)) {
            if (!keepSelection) removed.set(group, new Map());
            draw(group);
        }
        $("advanced").hidden = !user.edit || (!spec.metadata && !spec.tool_call_limits);
        $("advanced").textContent =
            [spec.metadata && "메타데이터", spec.tool_call_limits && "도구별 호출 한도"]
                .filter(Boolean)
                .join(", ") + " 코드로 편집";
    }
    return {
        load,
        template: () => blankDefinition(catalog.models),
        current: () => spec,
        refreshAgents: () => {
            if (spec) draw("subagents");
        },
    };
}
