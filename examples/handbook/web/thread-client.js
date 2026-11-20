// http://127.0.0.1:18107/ 의 개발자 콘솔에서 실행한다.
(async () => {
  const thread = "t1";
  const base = `/threads/${thread}`;
  const headers = { Authorization: "Bearer demo-jiyoung", "Content-Type": "application/json" };
  let lastSeq = null;

  async function request(path, options = {}) {
    const response = await fetch(base + path, { headers, ...options });
    if (!response.ok) throw new Error(`${response.status}: ${await response.text()}`);
    return response;
  }

  // 빈 줄에서 SSE 프레임이 끝난다. UTF-8 문자와 프레임은 네트워크 조각의 경계에 걸칠 수 있다.
  async function consume(response) {
    let pending = "";
    for await (const chunk of response.body.pipeThrough(new TextDecoderStream())) {
      pending += chunk;
      for (let boundary; (boundary = /\r?\n\r?\n/.exec(pending));) {
        const lines = pending.slice(0, boundary.index).split(/\r?\n/);
        pending = pending.slice(boundary.index + boundary[0].length);
        const data = lines.filter(line => line.startsWith("data:")).map(line => line.slice(5).trimStart());
        if (!data.length) continue;
        const event = JSON.parse(data.join("\n"));
        const id = lines.find(line => line.startsWith("id:"))?.slice(3).trim();
        console.log(event.type, event.delta ?? event);
        if (id && (lastSeq === null || BigInt(id) > BigInt(lastSeq))) lastSeq = id;
      }
    }
  }

  const after = () => lastSeq === null ? "" : `?after=${encodeURIComponent(lastSeq)}`;
  const message = content => ({ id: crypto.randomUUID(), role: "user", content });
  const body = (messages, resume = []) => JSON.stringify({
    threadId: thread, runId: crypto.randomUUID(), messages, resume,
    tools: [], state: {}, context: [], forwardedProps: {},
  });
  const postRun = async payload => consume(await request("/runs" + after(), { method: "POST", body: payload }));
  const snapshot = async () => (await request("")).json();

  const client = {
    snapshot,
    get lastSeq() { return lastSeq; },
    run: text => postRun(body([message(text)])),
    send: text => request("/messages", { method: "POST", body: body([message(text)]) }),
    watch: async signal => consume(await request("/events" + after(), { signal })),
    stop: () => request("/stop", { method: "POST" }),
    async approve() {
      const { pendingQuestions } = await snapshot();
      const question = pendingQuestions.find(q => q.tool === "publish" && q.kind === "approval");
      if (!question) throw new Error("대기 중인 게시 승인이 없습니다.");
      return postRun(body([], [{ interruptId: question.id, status: "resolved", payload: { approved: true } }]));
    },
  };

  window.meeting = client;
  await client.run("@검색봇 @정리봇 지난주 회의록 찾아서 게시해 줘");
  console.log("승인할 게시 내용을 확인한 뒤 await meeting.approve()를 실행하세요.");
  return client.snapshot();
})()
