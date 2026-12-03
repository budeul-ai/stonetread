import React, {useEffect} from 'react';
import Link from '@docusaurus/Link';
import useBaseUrl from '@docusaurus/useBaseUrl';
import useIsBrowser from '@docusaurus/useIsBrowser';
import {useHistory, useLocation} from '@docusaurus/router';
import Layout from '@theme/Layout';
import RuntimeDiagram from '../landing/RuntimeDiagram';
import RuntimeTheater from '../landing/RuntimeTheater';
import {scenes} from '../landing/runtime-flow';
import {FirstRun, BookingChapter, chapters, MoreExamples} from '../landing/HomeExamples';
import styles from '../landing/home.module.css';

const guideAnchors = ['시작하기', '앱으로-따라가기', '자주-쓰는-용어', '문서-사이트-실행'];

function BookingGuide() {
  const history = useHistory();
  const {pathname, search, hash} = useLocation();
  const params = new URLSearchParams(search);
  const requested = useIsBrowser() && (
    chapters.find(chapter => chapter.scene === params.get('booking')) ??
    chapters.find(chapter => '#' + chapter.anchor === hash)
  );
  const selected = requested || chapters[0];

  function selectTab(chapter) {
    if (chapter === selected) return;
    params.set('booking', chapter.scene);
    history.replace({pathname, search: params.toString(), hash});
  }
  function moveFocus(event, index) {
    const last = chapters.length - 1;
    const positions = {ArrowLeft: (index + last) % chapters.length, ArrowRight: (index + 1) % chapters.length, Home: 0, End: last};
    if (!(event.key in positions)) return;
    event.preventDefault();
    const tab = chapters[positions[event.key]];
    document.getElementById(tab.anchor).focus({preventScroll: true});
    selectTab(tab);
  }
  return <section className={styles.caseSection} aria-labelledby="booking-title">
    <div className={styles.sectionHead}>
      <div><p className={styles.kicker}>Python · 회의실 예약 앱</p><h2 id="booking-title">승인이 필요한 도구 만들기</h2></div>
      <Link className={styles.textLink} to="/demos/room-booking">전체 예제 보기</Link>
    </div>
    <div className={styles.bookingTabs} role="tablist" aria-label="회의실 예약 코드 예제">
      {chapters.map((chapter, index) => <button key={chapter.scene} type="button" role="tab" id={chapter.anchor}
        aria-controls={chapter.anchor + '-panel'} aria-selected={selected === chapter} tabIndex={selected === chapter ? 0 : -1}
        onClick={() => selectTab(chapter)} onKeyDown={event => moveFocus(event, index)}>{chapter.tab}</button>)}
    </div>
    <div className={styles.caseBody}>
      <aside className={styles.diagramRail}><RuntimeDiagram step={scenes[selected.scene]}/>
        <Link className={styles.structureLink} to="/design/overview">프레임워크 구조</Link>
      </aside>
      <div className={styles.chapters}>
        {chapters.map(chapter => <div key={chapter.scene} id={chapter.anchor + '-panel'} role="tabpanel"
          tabIndex={0} aria-labelledby={chapter.anchor} hidden={selected !== chapter}>
          <BookingChapter chapter={chapter}/>
        </div>)}
      </div>
    </div>
  </section>;
}

export default function Home() {
  const history = useHistory();
  const {hash, search} = useLocation();
  const guidePath = useBaseUrl('/guide');
  useEffect(() => {
    if (guideAnchors.some(name => hash === '#' + encodeURIComponent(name) || hash === '#' + name)) {
      history.replace({pathname: guidePath, hash, search});
    }
  }, [guidePath, hash, history, search]);
  return <Layout title="Agent Platform Framework" description="StoneTread의 Rust·Python SDK로 에이전트를 실행하고, 도구 호출과 사람의 승인을 연결하는 코드 예제.">
    <main className={styles.home}>
      <section className={styles.heroBand} aria-labelledby="stone-title"><div className={styles.hero}>
        <div className={styles.intro}>
          <p className={styles.kicker}>Rust / Python SDK</p>
          <h1 id="stone-title">StoneTread</h1>
          <p className={styles.lead}>Agent Platform Framework</p>
          <p className={styles.summary}>서울 날씨를 물으면 모델이 도구를 고르고, 엔진이 실행 결과를 받아 답을 보냅니다. 하나의 요청을 따라 StoneTread의 실행 구조를 살펴보세요.</p>
          <div className={styles.links}><Link className={styles.primary} to="/examples/quickstart">빠른 시작</Link>
            <Link className={styles.textLink} to="/guide">문서 가이드</Link></div>
        </div>
        <RuntimeTheater/>
      </div>
      <div className={styles.heroRun} id="quickstart"><FirstRun/></div>
      </section>
      <div className={styles.content}>
        <BookingGuide/>
        <MoreExamples/>
      </div>
    </main>
  </Layout>;
}
