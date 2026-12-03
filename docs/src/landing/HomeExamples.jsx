import React from 'react';
import Link from '@docusaurus/Link';
import CodeBlock from '@theme/CodeBlock';
import Tabs from '@theme/Tabs';
import TabItem from '@theme/TabItem';
import streamPython from '../../../examples/handbook/python/quickstart-stream.py?handbook-source';
import streamRust from '../../../examples/handbook/src/bin/quickstart-stream.rs?handbook-source';
import standalone from '../../../examples/handbook/src/bin/runtime-standalone.rs?handbook-source';
import streaming from '../../../examples/handbook/python/streaming-server.py?handbook-source';
import booking from '../../../examples/room-booking/app.py?handbook-source';
import trace from './room-trace.json';
import QuickstartTerminal from './QuickstartTerminal';
import styles from './home.module.css';

// Select complete lines from the runnable program. A renamed boundary fails
// the docs build instead of silently showing an empty or outdated example.
function excerpt(source, first, last = first) {
  const lines = source.split(/\r?\n/);
  const start = lines.findIndex(line => line.trimStart().startsWith(first));
  const end = lines.findIndex((line, index) => index >= start && line.trimStart().startsWith(last));
  if (start < 0 || end < start) throw new Error('Missing example source between ' + first + ' and ' + last);
  const selected = lines.slice(start, end + 1);
  const indent = Math.min(...selected.filter(line => line.trim()).map(line => line.length - line.trimStart().length));
  return selected.map(line => line.slice(indent)).join('\n');
}

const python = excerpt(streamPython, 'thread = "thread-1"', 'await runtime.run(');
const rust = [
  excerpt(streamRust, 'let thread = ThreadId::generate()', '.await?;'),
  excerpt(streamRust, 'runtime', '.await?;'),
].join('\n');

export function FirstRun() {
  return <div className={styles.editor} aria-label="날씨 에이전트의 첫 실행">
    <Tabs groupId="sdk-language" defaultValue="python" lazy>
      {[['python', 'Python', 'quickstart-stream.py', python], ['rust', 'Rust', 'quickstart-stream.rs', rust]]
        .map(([language, label, filename, source]) =>
          <TabItem key={language} value={language} label={label}>
            <Link className={styles.filename} to="/examples/quickstart#나오는-대로-받기"
              aria-label={filename + ' 전체 예제'}>{filename}</Link>
            <QuickstartTerminal language={language}/>
            <div className={styles.runSource}>
              <div className={styles.sourceLabel}>구독과 실행</div>
              <CodeBlock language={language}>{source}</CodeBlock>
            </div>
          </TabItem>)}
    </Tabs>
  </div>;
}

export const chapters = [
  {scene: 'request', tab: '요청 접수', title: '요청을 받고 이벤트 스트리밍하기',
    text: '예약 앱이 인증한 사용자의 메시지를 런타임에 전달합니다. respond()로 얻은 구독을 SSE 응답으로 보내면 화면이 실행 이벤트를 받습니다.',
    anchor: 'booking-request', api: 'Runtime.respond',
    code: excerpt(booking, 'response = await runtime.respond', ')'),
    result: trace.request.startEvent, resultLabel: '실행 시작'},
  {scene: 'approval', tab: '승인 조건', title: '도구에 승인 조건 선언하기',
    text: '모델이 reserve_room 호출을 요청하면 런타임은 질문을 저장하고 첫 실행을 마칩니다. 예약 함수는 담당자의 승인을 받은 뒤에 실행됩니다.',
    anchor: 'booking-tool', api: '@tool',
    code: excerpt(booking, '@tool(approval=True', 'return office.reserve('),
    result: trace.request.finishEvent + ' · ' + trace.request.wireOutcome + ' · ' + trace.request.reason, resultLabel: '첫 실행 종료'},
  {scene: 'continued', tab: '후속 실행', title: '담당자의 답으로 실행 이어가기',
    text: '앱은 담당자의 선택을 Answer.approve() 또는 Answer.reject()로 전달합니다. may_answer가 응답자를 확인하면 같은 대화에서 후속 실행이 그 답을 처리합니다.',
    anchor: 'booking-answer', api: 'Runtime.answer',
    code: [
      excerpt(booking, 'if decision.approved:', 'answer = Answer.reject('),
      '',
      excerpt(booking, 'continued_run = await runtime.answer'),
      excerpt(booking, 'result = await continued_run.wait()'),
    ].join('\n'),
    result: trace.approved.toolResult, resultLabel: '승인 시',
    alternative: trace.rejected.confirmed ? '예약 확정' : '예약 미확정'},
];

export function BookingChapter({chapter}) {
  return <article className={styles.chapter}>
    <header><span className={styles.apiName}>{chapter.api}</span><h3>{chapter.title}</h3></header>
    <p>{chapter.text}</p>
    <div className={styles.excerpt}>
      <CodeBlock language="python">{chapter.code}</CodeBlock>
      <div className={styles.observation}><span>{chapter.resultLabel}</span><samp>{chapter.result}</samp></div>
      {chapter.alternative && <div className={styles.observation}><span>거절 시</span><samp>{chapter.alternative}</samp></div>}
    </div>
  </article>;
}

const patterns = [
  {title: 'ID로 독립 작업 다시 열기', language: 'rust', label: 'Rust',
    text: '작업을 접수할 때 지정한 ID로 핸들을 다시 얻고 완료 결과를 읽습니다.',
    code: [excerpt(standalone, 'let key ='),
      excerpt(standalone, 'let reopened =', 'let result = reopened.wait')].join('\n'),
    path: '/components/runtime#독립-작업에-키를-부여하고-다시-열기'},
  {title: '마지막 이벤트부터 다시 구독하기', language: 'python', label: 'Python',
    text: '화면이 마지막으로 적용한 SSE 순번을 보내면 런타임이 그 위치에서 구독을 복원하고 이후 이벤트를 전달합니다.',
    code: excerpt(streaming, 'stream = await runtime.sse(thread, after=cursor)', 'return sse_response(stream)'),
    path: '/components/streaming#구독과-재접속'},
];

export function MoreExamples() {
  return <section className={styles.library} aria-labelledby="more-examples">
    <div className={styles.sectionHead}><h2 id="more-examples">작업과 구독 다시 열기</h2>
      <Link className={styles.textLink} to="/components">컴포넌트 가이드</Link></div>
    <div className={styles.patterns}>{patterns.map(pattern => <article key={pattern.path}>
      <span className={styles.apiName}>{pattern.label}</span>
      <h3><Link to={pattern.path}>{pattern.title}</Link></h3><p>{pattern.text}</p>
      <div className={styles.excerpt}><CodeBlock language={pattern.language}>{pattern.code}</CodeBlock></div>
    </article>)}</div>
  </section>;
}
