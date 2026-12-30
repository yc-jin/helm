import { useEffect, useState } from "react";
import { Avatar, Button, Card, Segmented, Select, SettingRow, Switch } from "@ui/kit";
import { useDesktopShell } from "@ui/data/shell-host";
import { openGuide } from "../quota/guide";
import { openProductTour } from "../tour/trigger";
import { isInteractiveDemoMode } from "@ui/data/demo-mode";
import { getGlobals, getSettingsHost, setMotionPreference, showView, useMotionPreference, useProfile, useTheme, useViewActive, useWorkbenchExtensions, type MotionPreference, type ThemePreference } from "@ui/data";
import { Block, Section, useSettingsSectionActive } from "./search";
import { WidgetLayouts } from "./widgets";

const themes: { value: ThemePreference; label: string }[] = [{ value: "system", label: "跟随系统" }, { value: "light", label: "浅色" }, { value: "dark", label: "深色" }];
const motions: { value: MotionPreference; label: string }[] = [{ value: "system", label: "跟随系统" }, { value: "reduced", label: "减少动态" }, { value: "off", label: "关闭" }];

const STARTS = [["quota", "概览"], ["stats", "统计"], ["projects", "项目"], ["sessions", "会话"], ["sources", "Agent 管理"], ["settings", "设置"]].map(([value, label]) => ({ value, label }));
const START_KEY = "agentusage.startView";
const savedStart = () => { try { const v = localStorage.getItem(START_KEY); return v === "usage" || v === "cost" ? "stats" : v || "quota"; } catch { return "quota"; } };
const KEYS = [["Ctrl K", "全站命令、项目直达与会话切换"], ["Ctrl B", "显示或隐藏左侧菜单"], ["Ctrl Shift B", "显示或隐藏右侧概要"], ["Ctrl F", "在阅读的会话里查找"], ["Ctrl Enter", "在快速切换里并排打开"], ["Esc", "关闭弹窗，或清空搜索"]];
const HOTKEY_PRESETS = ["Alt+Space", "Ctrl+Shift+H", "Alt+Shift+Q", "Ctrl+Alt+H"];

function formatRecordedAccelerator(event: KeyboardEvent): string | null {
  const mods: string[] = [];
  if (event.ctrlKey) mods.push("Ctrl");
  if (event.altKey) mods.push("Alt");
  if (event.shiftKey) mods.push("Shift");
  if (event.metaKey) mods.push("Win");
  if (!mods.length) return null;
  const key = event.key;
  if (["Control", "Alt", "Shift", "Meta", "Dead", "Process"].includes(key)) return null;
  let token = "";
  if (key === " ") token = "Space";
  else if (/^[a-z0-9]$/i.test(key)) token = key.toUpperCase();
  else if (/^F([1-9]|1[0-2])$/i.test(key)) token = key.toUpperCase();
  else if (["Tab", "Home", "End", "PageUp", "PageDown", "Insert", "Delete", "Backspace"].includes(key)) token = key;
  else if (key.startsWith("Arrow")) token = key.slice(5);
  else if ("`-=[]\\;',./".includes(key)) token = key;
  else return null;
  return [...mods, token].join("+");
}

export function General({ onEditProfile }: { onEditProfile: () => void }) {
  const profile = useProfile(), theme = useTheme(), motion = useMotionPreference();
  const name = profile.name || "本机用户", [start, setStart] = useState(savedStart), shell = useDesktopShell();
  const [recordingHotkey, setRecordingHotkey] = useState(false);
  const settingsActive = useViewActive("settings");
  const generalActive = useSettingsSectionActive("general");
  const hotkeyVisible = settingsActive && generalActive;
  const hotkey = shell.state?.hotkey ?? { enabled: false, accelerator: "Alt+Space", target: "mini" as const };
  useEffect(() => {
    if (!hotkeyVisible && recordingHotkey) setRecordingHotkey(false);
  }, [hotkeyVisible, recordingHotkey]);
  useEffect(() => {
    if (!recordingHotkey || !hotkeyVisible) return;
    const onKeyDown = (event: KeyboardEvent) => {
      event.preventDefault();
      event.stopPropagation();
      if (event.key === "Escape") {
        setRecordingHotkey(false);
        return;
      }
      const accel = formatRecordedAccelerator(event);
      if (!accel) return;
      setRecordingHotkey(false);
      void shell.set({ hotkey: { accelerator: accel } });
    };
    const onBlur = () => setRecordingHotkey(false);
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target instanceof Element ? event.target : null;
      if (!target?.closest("[data-settings-hotkey]")) setRecordingHotkey(false);
    };
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("blur", onBlur);
    window.addEventListener("pointerdown", onPointerDown, true);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("blur", onBlur);
      window.removeEventListener("pointerdown", onPointerDown, true);
    };
  }, [recordingHotkey, hotkeyVisible, shell]);
  const hotkeyOptions = HOTKEY_PRESETS.includes(hotkey.accelerator)
    ? HOTKEY_PRESETS.map(v => ({ value: v, label: v }))
    : [{ value: hotkey.accelerator, label: `${hotkey.accelerator}（自定义）` }, ...HOTKEY_PRESETS.map(v => ({ value: v, label: v }))];
  const changeStart = (value: string) => { setStart(value); try { localStorage.setItem(START_KEY, value); } catch { /* Stays the default next time. */ } };
  const canOpenGuide = Boolean(window.usageBridge || isInteractiveDemoMode());
  const extensionsEnabled = useWorkbenchExtensions();
  return <Section name="general" title="常规">
    <Block keywords="引导 首次 教程 使用 说明 连接 Agent 快速开始 导览">
      <Card title="快速开始">
        <div>
          <SettingRow
            title="功能导览"
            description={extensionsEnabled ? "走一遍概览、统计、全机空间清理、Agent 互联看板和会话阅读" : "走一遍概览、统计、全机空间清理和会话阅读"}
            control={<span data-settings-tour><Button variant="primary" size="compact" onClick={() => { openProductTour(); }}>{"开始"}</Button></span>}
          />
          {canOpenGuide ? (
            <SettingRow
              title="连接本机工具"
              description={extensionsEnabled ? "检查这台电脑上装了哪些 AI 编程工具，顺手接上额度账号或 MCP" : "检查这台电脑上装了哪些 AI 编程工具，顺手接上额度账号"}
              control={<span data-settings-guide><Button variant="secondary" size="compact" onClick={() => { openGuide(); }}>{"打开向导"}</Button></span>}
            />
          ) : null}
        </div>
      </Card>
    </Block>
    <Block keywords={themes.map(item => item.label).join(" ") + " " + motions.map(item => item.label).join(" ")}>
      <Card title="外观与显示">
        <div>
          <SettingRow title="色彩外观" control={<Select value={theme} onChange={value => getSettingsHost().theme.set(value)} options={themes} aria-label="外观" />} />
          <SettingRow title="界面动效" control={<Select value={motion} onChange={setMotionPreference} options={motions} aria-label="界面动效" />} />
          <SettingRow title="启动时打开" control={<Select value={start} onChange={changeStart} options={STARTS} aria-label="启动时打开" />} />
        </div>
      </Card>
    </Block>
    {shell.state ? <Block keywords="托盘 开机 自启 后台 关闭窗口 全局 热键 呼出 迷你卡 Alt Space">
      <Card title="后台运行与全局热键">
        <div data-settings-desktop>
          {shell.state.tray ? <SettingRow title="关闭窗口后留在托盘" control={<Switch labelHidden label="关闭窗口后留在托盘" checked={shell.state.closeToTray} onChange={value => void shell.set({ closeToTray: value })} />} /> : null}
          <SettingRow title="开机时启动，留在托盘" description={shell.state.login.available ? undefined : "安装版才能设置"} control={<Switch labelHidden label="开机时启动，留在托盘" checked={shell.state.login.open} disabled={!shell.state.login.available} onChange={value => void shell.set({ login: value })} />} />
          <SettingRow
            title="全局呼出热键"
            description="在任意编辑器或终端中一键呼出 Helm（默认关闭，不占用系统快捷键）"
            control={<Switch labelHidden label="启用全局呼出热键" checked={hotkey.enabled} onChange={value => void shell.set({ hotkey: { enabled: value } })} />}
          />
          <SettingRow
            title="快捷键组合"
            description={recordingHotkey ? "请直接按下组合键（需含 Ctrl/Alt/Shift），按 Esc 取消" : "冲突时自动提示，不覆盖现有程序热键"}
            control={
              <div className="flex items-center gap-2" data-settings-hotkey>
                <Select
                  value={hotkey.accelerator}
                  onChange={value => void shell.set({ hotkey: { accelerator: value } })}
                  options={hotkeyOptions}
                  aria-label="全局呼出快捷键组合"
                />
                <Button variant={recordingHotkey ? "primary" : "secondary"} size="compact" onClick={() => setRecordingHotkey(v => !v)}>
                  {recordingHotkey ? "按下组合键…" : "录制"}
                </Button>
              </div>
            }
          />
          <SettingRow
            title="热键呼出目标"
            control={
              <Segmented
                size="compact"
                value={hotkey.target}
                onChange={target => void shell.set({ hotkey: { target } })}
                aria-label="全局热键呼出目标"
                items={[
                  { value: "mini", label: "托盘迷你卡" },
                  { value: "main", label: "主窗口" },
                ]}
              />
            }
          />
        </div>
      </Card>
    </Block> : null}
    <WidgetLayouts />
    <Block keywords="快捷键 键盘">
      <Card title="快捷键">
        <div data-settings-keys>{KEYS.map(([keys, what]) => <SettingRow key={keys} title={what} control={<span className="text-caption tabular-nums text-muted-foreground">{keys}</span>} />)}</div>
      </Card>
    </Block>
    <Block>
      <Card title="个人资料">
        <div className="flex items-center justify-between gap-3" data-profile-summary>
          <div className="flex min-w-0 items-center gap-3">
            <Avatar initials={getGlobals().profileModel.initials(name)} label={name} tone={profile.tone} photo={profile.photo} size={40} />
            <div className="flex min-w-0 flex-col gap-1"><span className="truncate text-subtitle font-semibold text-foreground">{name}</span><span className="truncate text-caption text-muted-foreground">{profile.bio}</span></div>
          </div>
          <Button variant="secondary" className="shrink-0" onClick={onEditProfile}>编辑资料</Button>
        </div>
      </Card>
    </Block>
  </Section>;
}
