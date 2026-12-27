/**
 * Calls onViewed once, after at least half of the element has been on screen in a
 * visible tab for durationMs without a break. Returns a stop function.
 */
export function watchAdView(element, onViewed, durationMs = 1000) {
  let ratio = 0;
  let timer = null;
  const stop = () => {
    clearTimeout(timer);
    observer.disconnect();
    document.removeEventListener("visibilitychange", update);
  };
  const update = () => {
    if (ratio < 0.5 || document.visibilityState !== "visible") {
      clearTimeout(timer);
      timer = null;
    } else if (timer === null) {
      timer = setTimeout(() => {
        stop();
        onViewed();
      }, durationMs);
    }
  };
  const observer = new IntersectionObserver(
    (entries) => {
      ratio = entries[entries.length - 1].intersectionRatio;
      update();
    },
    { threshold: [0, 0.5, 1] },
  );
  document.addEventListener("visibilitychange", update);
  observer.observe(element);
  return stop;
}
