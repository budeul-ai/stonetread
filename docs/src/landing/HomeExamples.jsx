import React from 'react';
import Link from '@docusaurus/Link';
import CodeBlock from '@theme/CodeBlock';
import standalone from '../../../examples/handbook/src/bin/runtime-standalone.rs?handbook-source';
import streaming from '../../../examples/handbook/python/streaming-server.py?handbook-source';
import booking from '../../../examples/room-booking/app.py?handbook-source';
import trace from './room-trace.json';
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

export const chapters = [
  {scene: 'request', tab: '요청 접수', title: '요청을 받고 이벤트 스트리밍하기',
    text: '예약 앱이 인증한 사용자의 메시지를 런타임에 전달합니다. respond()로 얻은 구독을 SSE 응답으로 보내면 화면이 실행 이벤트를 받습니다.',
    anchor: 'booking-request', api: 'Runtime.respond',
    code: [
      'from fastapi.responses import StreamingResponse',
      'from stonetread import SSE_HEADERS',
      '',
      excerpt(booking, 'response = await runtime.respond', ')'),
    ].join('\n'),
    result: trace.request.startEvent, resultLabel: '실행 시작'},
  {scene: 'approval', tab: '승인 조건', title: '도구에 승인 조건 선언하기',
    text: '모델이 reserve_room 호출을 요청하면 런타임은 질문을 저장하고 첫 실행을 마칩니다. 예약 함수는 담당자의 승인을 받은 뒤에 실행됩니다.',
    anchor: 'booking-tool', api: '@tool',
    code: [
      'from stonetread import ToolContext, ToolError, tool',
      '',
      excerpt(booking, '@tool(approval=True', 'return office.reserve('),
    ].join('\n'),
    result: trace.request.finishEvent + ' · ' + trace.request.wireOutcome + ' · ' + trace.request.reason, resultLabel: '첫 실행 종료'},
  {scene: 'continued', tab: '후속 실행', title: '담당자의 답으로 실행 이어가기',
    text: '앱은 담당자의 선택을 Answer.approve() 또는 Answer.reject()로 전달합니다. may_answer가 응답자를 확인하면 같은 대화에서 후속 실행이 그 답을 처리합니다.',
    anchor: 'booking-answer', api: 'Runtime.answer',
    code: [
      'from stonetread import Answer',
      '',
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
      <CodeBlock title="app.py" showLineNumbers language="python">{chapter.code}</CodeBlock>
      <div className={styles.observation}><span>{chapter.resultLabel}</span><samp>{chapter.result}</samp></div>
      {chapter.alternative && <div className={styles.observation}><span>거절 시</span><samp>{chapter.alternative}</samp></div>}
    </div>
  </article>;
}

const patterns = [
  {title: 'ID로 독립 작업 다시 열기', language: 'rust', label: 'Rust',
    text: '작업을 접수할 때 지정한 ID로 핸들을 다시 얻고 완료 결과를 읽습니다.',
    code: [
      excerpt(standalone, 'use stonetread::prelude::'),
      '',
      excerpt(standalone, 'let revision_id ='),
      excerpt(standalone, 'let reopened =', 'let result = reopened.wait')].join('\n'),
    path: '/components/runtime#독립-작업에-키를-부여하고-다시-열기'},
  {title: '마지막 이벤트부터 다시 구독하기', language: 'python', label: 'Python',
    text: '화면이 마지막으로 적용한 SSE 순번을 보내면 런타임이 그 위치에서 구독을 복원하고 이후 이벤트를 전달합니다.',
    code: [
      'from fastapi import Request',
      'from fastapi.responses import StreamingResponse',
      'from stonetread import Runtime, last_event_id',
      '',
      excerpt(streaming, 'async def events(', 'return sse_response(stream)'),
    ].join('\n'),
    path: '/components/streaming#구독과-재접속'},
];

export function MoreExamples() {
  return <section className={styles.library} aria-labelledby="more-examples">
    <div className={styles.sectionHead}><h2 id="more-examples">작업과 구독 다시 열기</h2>
      <Link className={styles.textLink} to="/components">컴포넌트 가이드</Link></div>
    <div className={styles.patterns}>{patterns.map(pattern => <article key={pattern.path}>
      <span className={styles.apiName}>{pattern.label}</span>
      <h3><Link to={pattern.path}>{pattern.title}</Link></h3><p>{pattern.text}</p>
      <div className={styles.excerpt}><CodeBlock title={pattern.language === 'rust' ? 'runtime-standalone.rs' : 'streaming-server.py'} showLineNumbers language={pattern.language}>{pattern.code}</CodeBlock></div>
    </article>)}</div>
  </section>;
}
