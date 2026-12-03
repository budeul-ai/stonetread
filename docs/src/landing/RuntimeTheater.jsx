import React, {useEffect, useRef, useState} from 'react';
import {period, phases, stillTime} from './instrument-story';
import pins from './runtime-pins.json';
import film from './runtime-cutaway.mp4';
import poster from './runtime-cutaway.webp';
import styles from './theater.module.css';

const wrap = (value) => ((value % period) + period) % period;
const clamp = (n, a, b) => Math.max(a, Math.min(b, n));

// The film and the interactive camera share the same twelve-second animation.
// Start with the film so the first frame never waits for a graphics context.
function mountStage(host, onPhase, onPause) {
    const video = host.querySelector('video');
    const canvas = host.querySelector('canvas');
    const media = window.matchMedia('(prefers-reduced-motion: reduce)');
    let userPause = null,
        visible = false,
        disposed = false,
        frame = 0,
        previous = 0;
    let instrument,
        loading,
        unavailable = false,
        time = media.matches ? stillTime : 0;
    let width = 1,
        height = 1,
        turn = 0,
        tilt = 0,
        targetTurn = 0,
        targetTilt = 0;
    let pointer,
        lastPhase = -1,
        scrollY = window.scrollY;
    const paused = () => userPause ?? media.matches;
    const running = () => visible && !document.hidden && !paused();
    function requestFrame() {
        if (!disposed && visible && !document.hidden && !frame) frame = requestAnimationFrame(draw);
    }
    function renderTime() {
        return instrument ? time : video.readyState >= 2 ? video.currentTime : time;
    }
    function draw(now) {
        frame = 0;
        const delta = previous ? Math.min((now - previous) / 1000, 0.1) : 0;
        previous = now;
        let x, y;
        if (instrument) {
            if (running()) time = wrap(time + delta);
            const rate = paused() ? 1 : 1 - Math.exp(-Math.max(delta, 0.005) * 19);
            turn += (targetTurn - turn) * rate;
            tilt += (targetTilt - tilt) * rate;
            const pose = instrument.render(time, turn, tilt);
            x = pose.x / width;
            y = pose.y / height;
        } else {
            time = renderTime();
            const [px, py] = pins[Math.floor((wrap(time) / period) * pins.length) % pins.length];
            x = px / 1000;
            y = py / 1000;
        }
        const phase = phases.findLastIndex((part) => wrap(time) / period >= part.at);
        if (phase !== lastPhase) {
            lastPhase = phase;
            onPhase(phase);
        }
        host.style.setProperty('--pin-x', clamp(x * 100, 2, 98).toFixed(2) + '%');
        host.style.setProperty('--pin-y', clamp(y * 100, 4, 96).toFixed(2) + '%');
        host.style.setProperty('--progress', (wrap(time) / period).toFixed(4));
        host.dataset.flip = String(x > 0.58);
        if (running() && (instrument || !video.paused)) requestFrame();
    }

    function resize() {
        width = host.clientWidth || 1;
        height = host.clientHeight || 1;
        instrument?.resize(width, height, Math.min(window.devicePixelRatio || 1, 1.7));
        requestFrame();
    }
    async function openInstrument() {
        if (instrument || unavailable || disposed) return;
        if (!loading)
            loading = import('./runtime-instrument')
                .then(({createInstrument}) => {
                    if (disposed) return;
                    const playhead = renderTime();
                    instrument = createInstrument(canvas);
                    time = playhead;
                    video.pause();
                    host.dataset.mode = 'webgl';
                    resize();
                })
                .catch(() => {
                    unavailable = true;
                })
                .finally(() => {
                    loading = null;
                });
        return loading;
    }
    function seek(seconds) {
        time = wrap(seconds);
        if (!instrument && video.readyState >= 1 && Number.isFinite(video.duration))
            video.currentTime = time;
        requestFrame();
    }
    function sync() {
        previous = 0;
        onPause(paused());
        if (!running() || instrument) video.pause();
        else {
            if (media.matches && !video.currentSrc) video.src = film;
            video.play().catch((error) => {
                // A pause or seek can interrupt an outstanding play request.
                if (!disposed && running() && error.name !== 'AbortError') openInstrument();
            });
        }
        requestFrame();
    }
    function preferenceChanged() {
        userPause = null;
        if (media.matches) seek(stillTime);
        sync();
    }
    function loaded() {
        if (media.matches && userPause === null) seek(stillTime);
        requestFrame();
    }
    function onScroll() {
        const next = window.scrollY,
            delta = next - scrollY;
        scrollY = next;
        if (running() && Math.abs(delta) > 0.5) {
            seek(renderTime() + clamp(delta / Math.max(height, 360), -1, 1) * period * 0.64);
        }
    }
    function down(event) {
        if (!event.isPrimary || event.button !== 0) return;
        pointer = {
            id: event.pointerId,
            x: event.clientX,
            y: event.clientY,
            turn: targetTurn,
            tilt: targetTilt,
            time: renderTime(),
        };
        host.setPointerCapture(event.pointerId);
    }
    function move(event) {
        if (pointer?.id !== event.pointerId) return;
        const dx = event.clientX - pointer.x,
            dy = event.clientY - pointer.y;
        if (Math.abs(dx) + Math.abs(dy) < 3) return;
        if (unavailable) {
            seek(pointer.time + (dx / width) * period);
            return;
        }
        targetTurn = pointer.turn - (dx / width) * Math.PI * 1.65;
        targetTilt = clamp(pointer.tilt + (dy / height) * 0.7, -0.32, 0.55);
        openInstrument();
        requestFrame();
    }
    function end() {
        pointer = null;
    }
    function toggle() {
        userPause = !paused();
        sync();
    }
    function key(event) {
        if (event.key === ' ') {
            event.preventDefault();
            toggle();
            return;
        }
        if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return;
        event.preventDefault();
        const sign = event.key === 'ArrowLeft' ? -1 : 1;
        if (unavailable) seek(renderTime() + sign * 0.9);
        else {
            targetTurn += sign * 0.24;
            openInstrument();
            requestFrame();
        }
    }
    function lost() {
        instrument?.dispose();
        instrument = null;
        unavailable = true;
        host.dataset.mode = 'film';
        seek(time);
        sync();
    }
    const sizes = new ResizeObserver(resize);
    const visibility = new IntersectionObserver(([entry]) => {
        visible = entry.isIntersecting;
        scrollY = window.scrollY;
        sync();
    });
    host.dataset.mode = 'film';
    sizes.observe(host);
    visibility.observe(host);
    window.addEventListener('scroll', onScroll, {passive: true});
    document.addEventListener('visibilitychange', sync);
    media.addEventListener('change', preferenceChanged);
    host.addEventListener('pointerdown', down);
    host.addEventListener('pointermove', move);
    host.addEventListener('lostpointercapture', end);
    host.addEventListener('keydown', key);
    canvas.addEventListener('webglcontextlost', lost);
    video.addEventListener('loadeddata', loaded);
    video.addEventListener('seeked', requestFrame);
    video.addEventListener('playing', requestFrame);
    video.addEventListener('error', openInstrument);
    resize();
    sync();
    return {
        toggle,
        dispose() {
            disposed = true;
            cancelAnimationFrame(frame);
            video.pause();
            instrument?.dispose();
            sizes.disconnect();
            visibility.disconnect();
            window.removeEventListener('scroll', onScroll);
            document.removeEventListener('visibilitychange', sync);
            media.removeEventListener('change', preferenceChanged);
            host.removeEventListener('pointerdown', down);
            host.removeEventListener('pointermove', move);
            host.removeEventListener('lostpointercapture', end);
            host.removeEventListener('keydown', key);
            canvas.removeEventListener('webglcontextlost', lost);
            video.removeEventListener('loadeddata', loaded);
            video.removeEventListener('seeked', requestFrame);
            video.removeEventListener('playing', requestFrame);
            video.removeEventListener('error', openInstrument);
        },
    };
}

export default function RuntimeTheater() {
    const host = useRef(null),
        stage = useRef(null);
    const [index, setIndex] = useState(0),
        [paused, setPaused] = useState(false);
    useEffect(() => {
        stage.current = mountStage(host.current, setIndex, setPaused);
        return () => {
            stage.current.dispose();
            stage.current = null;
        };
    }, []);
    const part = phases[index];
    return (
        <figure className={styles.theater} aria-label="날씨 Quickstart의 3D 실행 흐름">
            <div
                className={styles.viewport}
                ref={host}
                role="group"
                tabIndex={0}
                aria-label="3D 모형. 드래그나 좌우 방향키로 회전하고 스페이스로 움직임을 멈춥니다."
            >
                <video
                    className={styles.film}
                    poster={poster}
                    autoPlay
                    muted
                    loop
                    playsInline
                    preload="auto"
                    width="1200"
                    height="720"
                    aria-hidden="true"
                    disablePictureInPicture
                >
                    <source
                        src={film}
                        type="video/mp4"
                        media="(prefers-reduced-motion: no-preference)"
                    />
                </video>
                <canvas className={styles.live} aria-hidden="true" />
                <div className={styles.pin} aria-hidden="true">
                    <span>{part.part}</span>
                </div>
                <div className={styles.progress} aria-hidden="true">
                    <i />
                </div>
            </div>
            <figcaption className={styles.caption}>
                <div className={styles.phase}>
                    <strong>{part.name}</strong>
                    <code>{part.detail}</code>
                </div>
                <div className={styles.actions}>
                    <span>드래그로 회전 · 스크롤로 탐색</span>
                    <button
                        type="button"
                        onClick={() => stage.current?.toggle()}
                        aria-label={paused ? '3D 애니메이션 계속' : '3D 애니메이션 일시정지'}
                        title={paused ? '애니메이션 계속' : '애니메이션 일시정지'}
                    >
                        <i className={paused ? styles.play : styles.pause} aria-hidden="true" />
                    </button>
                </div>
            </figcaption>
        </figure>
    );
}
