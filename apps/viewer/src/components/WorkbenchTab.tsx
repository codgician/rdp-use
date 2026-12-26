import { useEffect, useState } from "react";
import type { IDockviewPanelHeaderProps } from "dockview-react";
import {
  AppsListFilled,
  AppsListRegular,
  DesktopFilled,
  DesktopRegular,
  Dismiss12Regular,
  PlugConnectedFilled,
  PlugConnectedRegular,
  TimelineFilled,
  TimelineRegular,
  WindowConsoleFilled,
  WindowConsoleRegular,
} from "@fluentui/react-icons";
import { useWorkbench } from "../WorkbenchContext";
import styles from "./WorkbenchTab.module.css";

export type PanelIconKind = "desktop" | "trajectory" | "terminals" | "forwards" | "sessions";

export interface WorkbenchTabParams {
  icon?: PanelIconKind;
  targetId?: string;
  closable?: boolean;
}

function renderIcon(kind: PanelIconKind | undefined, active: boolean) {
  const size = 15;
  switch (kind) {
    case "desktop":
      return active ? <DesktopFilled fontSize={size} /> : <DesktopRegular fontSize={size} />;
    case "trajectory":
      return active ? <TimelineFilled fontSize={size} /> : <TimelineRegular fontSize={size} />;
    case "terminals":
      return active ? <WindowConsoleFilled fontSize={size} /> : <WindowConsoleRegular fontSize={size} />;
    case "forwards":
      return active ? <PlugConnectedFilled fontSize={size} /> : <PlugConnectedRegular fontSize={size} />;
    case "sessions":
      return active ? <AppsListFilled fontSize={size} /> : <AppsListRegular fontSize={size} />;
    default:
      return null;
  }
}

export function WorkbenchTab({ api, params }: IDockviewPanelHeaderProps<WorkbenchTabParams>) {
  const [title, setTitle] = useState(api.title ?? "");
  const [active, setActive] = useState(api.isActive);
  const { sessions } = useWorkbench();

  useEffect(() => {
    const d1 = api.onDidTitleChange((e) => setTitle(e.title));
    const d2 = api.onDidActiveChange((e) => setActive(e.isActive));
    return () => {
      d1.dispose();
      d2.dispose();
    };
  }, [api]);

  const session = params?.targetId ? sessions.find((s) => s.targetId === params.targetId) : undefined;
  const takeoverArmed = Boolean(session?.humanTakeover);

  return (
    <div className={styles.tab} data-testid="workbench-tab" data-active={active}>
      <span className={styles.icon} aria-hidden="true">
        {renderIcon(params?.icon, active)}
      </span>
      <span>{title}</span>
      {takeoverArmed && (
        <span className={styles.takeoverDot} title="Human Takeover active on this session" />
      )}
      {params?.closable && (
        <button
          type="button"
          className={styles.closeBtn}
          aria-label={`Close ${title} tab`}
          onPointerDown={(e) => e.stopPropagation()}
          onClick={(e) => {
            e.stopPropagation();
            api.close();
          }}
        >
          <Dismiss12Regular />
        </button>
      )}
    </div>
  );
}
