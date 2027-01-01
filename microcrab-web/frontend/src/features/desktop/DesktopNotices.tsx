import { useLayoutEffect, useRef, type ReactNode } from "react";

export function DesktopNotices({ children }: { children: ReactNode }) {
  const ref = useRef<HTMLDivElement>(null);

  // Re-observe after renders because the workspace mounts when the daemon starts.
  useLayoutEffect(() => {
    const notices = ref.current;
    if (!notices) return;
    let frame = 0;

    const update = () => {
      const center = document.querySelector<HTMLElement>(".mc-desk-workspace-center");
      const rect = center?.getBoundingClientRect();
      if (!center || !rect || rect.width <= 0) {
        notices.style.right = "";
        notices.style.top = "";
        notices.style.width = "";
        return;
      }
      let right = rect.right;
      let left = rect.left;
      const inspector = document.querySelector<HTMLElement>(
        '.mc-desk-inspector[data-overlay="true"]',
      );
      if (inspector) {
        const overlay = inspector.getBoundingClientRect();
        if (overlay.left > left + 180) right = Math.min(right, overlay.left);
        else {
          // On very narrow windows, keep the inspector tabs accessible.
          notices.style.top = `${Math.round(overlay.top + 56)}px`;
        }
      }
      if (!inspector || inspector.getBoundingClientRect().left > left + 180) {
        notices.style.top = `${Math.round(rect.top + 52)}px`;
      }
      const sidebar = document.querySelector<HTMLElement>(
        '.mc-desk-sidebar[data-overlay="true"]',
      );
      if (sidebar) {
        const overlay = sidebar.getBoundingClientRect();
        if (right - overlay.right > 180) left = Math.max(left, overlay.right);
      }
      const available = Math.max(160, right - left - 24);
      const width = Math.min(440, available, window.innerWidth - 24);
      notices.style.width = `${Math.round(width)}px`;
      const desiredRight = window.innerWidth - right + 12;
      notices.style.right = `${Math.round(
        Math.max(12, Math.min(desiredRight, window.innerWidth - width - 12)),
      )}px`;
    };

    update();
    const schedule = () => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(update);
    };
    const observer = new ResizeObserver(schedule);
    observer.observe(document.documentElement);
    document
      .querySelectorAll(
        ".mc-desk-workspace-center, .mc-desk-inspector, .mc-desk-sidebar",
      )
      .forEach((element) => {
        observer.observe(element);
      });
    window.addEventListener("resize", schedule);
    return () => {
      cancelAnimationFrame(frame);
      observer.disconnect();
      window.removeEventListener("resize", schedule);
    };
  });

  return (
    <div className="mc-desk-notices" ref={ref}>
      {children}
    </div>
  );
}
