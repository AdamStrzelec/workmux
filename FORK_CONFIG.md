# Konfiguracja środowiska pod `workmux` (sidebar, skróty, statusy `waiting`)

Dokument opisuje lokalne zmiany w plikach konfiguracyjnych poza repozytorium `workmux` (tmux, Kitty, `workmux`, Claude Code, Antigravity CLI), tak aby łatwo odtworzyć je na innym użytkowniku lub maszynie po zainstalowaniu forka (`AdamStrzelec/workmux`, branch `adam`).

## Szybka checklista wdrożenia na nowym userze

1. Zainstaluj `workmux` z brancha `adam` i uruchom `workmux setup` (rejestruje bazowe hooki dla wykrytych agentów).
2. Zaktualizuj 5 plików opisanych poniżej:
   - `~/.config/workmux/config.yaml` — żółty trójkąt dla statusu `waiting`
   - `~/.tmux.conf` — skróty nawigacji i przełączania sidebara (`M-Up`/`M-Down`, `M-j`/`M-k`, `M-s`, `M-S`)
   - `~/.config/kitty/kitty.conf` — mapowanie `Cmd+s` / `Cmd+Shift+s` na `alt+s` / `alt+shift+s` (macOS / Kitty)
   - `~/.claude/settings.json` — natychmiastowy hook `PermissionRequest` → `waiting`
   - `~/.gemini/config/hooks.json` — obejście `waiting` dla `agy` (`PreToolUse`/`PostToolUse`)
3. Przeładuj konfigurację (sekcja [Przeładowanie i weryfikacja](#przeładowanie-i-weryfikacja)).

---

## 1. `workmux` — ikona uwagi (żółty trójkąt)

Plik: `~/.config/workmux/config.yaml`

Dodaj sekcję `status_icons` (wymaga `nerdfont: true`, glif `` to `U+F071` / `nf-fa-warning`, kolor `#f9e2af` z Catppuccin Mocha):

```yaml
nerdfont: true
mode: session
split_panes: false
theme: night-sorbet

status_icons:
  waiting: "#[fg=#f9e2af,bold]#[fg=default,nobold]"

# Opcjonalnie domyślny tryb wyświetlania sidebara: "agents" (domyślnie) lub "sessions" (wszystkie sesje tmux)
# sidebar:
#   mode: agents
```

> Zakończenie `#[fg=default,nobold]` zapobiega rozlewaniu się koloru na dalszą część nazwy okna w pasku statusu tmuxa.
>
> **Tryby widoku sidebara (`agents` ↔ `sessions`):** będąc sfokusowanym w sidebarze (`Cmd+s`), naciśnij **`Tab`**, aby natychmiast przełączać między listą aktywnych agentów a listą wszystkich sesji tmux (również tych bez uruchomionego agenta, z liczbą okien i podsumowaniem statusów agentów). Dostępne też z CLI: `workmux sidebar mode [agents|sessions]`.

---

## 2. `tmux` — bezpośrednia nawigacja po agentach w sidebarze

Plik: `~/.tmux.conf` (sekcja **po** załadowaniu `common.conf`, żeby nadpisać domyślne bindy `M-j`/`M-k`/`M-Up`/`M-Down`).

### Zachowanie skrótów

| Skrót (macOS / Kitty) | Skrót (Linux / tmux) | Działanie |
| --- | --- | --- |
| `Cmd + ↓` / `Cmd + ↑` | `Alt + ↓` / `Alt + ↑` | Zawsze przełącza na kolejnego / poprzedniego agenta w sidebarze (`workmux sidebar next` / `prev`). Gdy sidebar nie działa → fallback do paneli / Neovima. |
| `Cmd + j` / `Cmd + k` | `Alt + j` / `Alt + k` | **Bezkolizyjne:** w Neovimie obsługuje splity (`smart-splits.nvim`), przy pionowym splicie przechodzi na panel niżej/wyżej, a na krawędzi okna (lub bez pionowego splitu) przełącza agentów w sidebarze. |
| `Cmd + s` | `Alt + s` | Przełącza fokus między sidebarem (`{left}`) a ostatnim panelem terminala. |
| `Cmd + Shift + s` | `Alt + Shift + s` | Włącza lub wyłącza sidebar (`workmux sidebar` — toggle). |
| `Cmd + h` / `Cmd + ←` | `Alt + h` / `Alt + ←` | Omija sidebar po lewej stronie i przechodzi do poprzedniego okna. |

### Fragment do `~/.tmux.conf`

```tmux
# Sidebar workmuxa: Alt+h/Alt+Left go omija (panel po lewej to sidebar = traktuj jak
# krawędź i przejdź do poprzedniego taba). Alt+s = skok do sidebara i z powrotem.
# Alt+Shift+s (w Kitty: Cmd+Shift+s) = włącz / wyłącz sidebar (toggle).
# Alt+Up/Alt+Down (w Kitty: Cmd+Up/Cmd+Down) = zawsze poprzedni/następny agent w sidebarze.
# Alt+j/Alt+k (w Kitty: Cmd+j/Cmd+k) = najpierw vim / pionowy split, na krawędzi agent z sidebara.
%hidden IS_VIM="#{&&:#{@pane-is-vim},#{m:*vim,#{pane_current_command}}}"
bind -n M-h    if -F "$IS_VIM" { send-keys M-h } { if -F "#{pane_at_left}" { previous-window } { select-pane -L ; if -F "#{==:#{@workmux_role},sidebar}" { last-pane ; previous-window } } }
bind -n M-Left if -F "$IS_VIM" { send-keys M-h } { if -F "#{pane_at_left}" { previous-window } { select-pane -L ; if -F "#{==:#{@workmux_role},sidebar}" { last-pane ; previous-window } } }
bind -n M-j    if -F "$IS_VIM" { send-keys M-j } { if -F "#{&&:#{pane_at_bottom},#{!=:#{@workmux_sidebar_agents},}}" { run-shell -b 'TMUX_PANE="#{pane_id}" PATH="/opt/homebrew/bin:$HOME/.cargo/bin:$PATH" workmux sidebar next' } { select-pane -D } }
bind -n M-k    if -F "$IS_VIM" { send-keys M-k } { if -F "#{&&:#{pane_at_top},#{!=:#{@workmux_sidebar_agents},}}" { run-shell -b 'TMUX_PANE="#{pane_id}" PATH="/opt/homebrew/bin:$HOME/.cargo/bin:$PATH" workmux sidebar prev' } { select-pane -U } }
bind -n M-Down if -F "#{!=:#{@workmux_sidebar_agents},}" { run-shell -b 'TMUX_PANE="#{pane_id}" PATH="/opt/homebrew/bin:$HOME/.cargo/bin:$PATH" workmux sidebar next' } { if -F "#{&&:#{@pane-is-vim},#{m:*vim,#{pane_current_command}}}" { send-keys M-j } { select-pane -D } }
bind -n M-Up   if -F "#{!=:#{@workmux_sidebar_agents},}" { run-shell -b 'TMUX_PANE="#{pane_id}" PATH="/opt/homebrew/bin:$HOME/.cargo/bin:$PATH" workmux sidebar prev' } { if -F "#{&&:#{@pane-is-vim},#{m:*vim,#{pane_current_command}}}" { send-keys M-k } { select-pane -U } }
bind -n M-s    if -F "#{==:#{@workmux_role},sidebar}" { last-pane } { select-pane -t "{left}" }
bind -n M-S    run-shell -b 'TMUX_PANE="#{pane_id}" PATH="/opt/homebrew/bin:$HOME/.cargo/bin:$PATH" workmux sidebar'
```

**Uwagi techniczne:**
- `TMUX_PANE="#{pane_id}"` przekazuje dokładny panel, z którego wywołano skrót (potrzebne, gdy serwer tmuxa obsługuje wiele okien/klientów).
- `PATH="/opt/homebrew/bin:$HOME/.cargo/bin:$PATH"` zapewnia znalezienie zarówno `workmux`, jak i `tmux` w nieinteraktywnym `run-shell` na macOS (na Linuxie nie przeszkadza — nieistniejący `/opt/homebrew/bin` jest ignorowany).
- Wymaga uruchomionego sidebara (`workmux sidebar`), ponieważ daemon publikuje listę agentów w globalnej opcji tmuxa `@workmux_sidebar_agents`.

---

## 3. `Kitty` (macOS) — mapowanie `Cmd` na `Alt`

Plik: `~/.config/kitty/kitty.conf`

Upewnij się, że w sekcji klawiszy masz poniższe mapowania (`cmd+s` zamiast wcześniejszego `cmd+b`):

```conf
map cmd+left     send_key alt+left
map cmd+right    send_key alt+right
map cmd+up       send_key alt+up
map cmd+down     send_key alt+down
map cmd+h        send_key alt+h
map cmd+j        send_key alt+j
map cmd+k        send_key alt+k
map cmd+l        send_key alt+l

# Cmd+s -> Alt+s (tmux M-s: toggle focus sidebar <-> terminal; zamiast cmd+b)
# Cmd+Shift+s -> ESC+S (tmux M-S: włącz / wyłącz sidebar; send_text zamiast send_key,
# bo send_key alt+shift+s wysyła CSI 115;4u zamiast \x1bS przy term=xterm-256color)
map cmd+s        send_key alt+s
map cmd+shift+s  send_text all \x1bS
# map cmd+b        send_key alt+s
```

> **Uwaga dot. `tmux-resurrect`:** po zmianie `cmd+s` z `ctrl+s` na `alt+s`, zapis sesji nadal działa przez fizyczne `Ctrl + b`, `Ctrl + s`.

Na Linuxie nie trzeba nic mapować w Kitty — te same bindy działają bezpośrednio z klawiszem `Alt`.

---

## 4. Hooki statusu `waiting` dla agentów AI

### Claude Code (`~/.claude/settings.json`)

Obok standardowego hooka `Notification` (instalowanego przez `workmux setup`) dodaj w sekcji `"hooks"` również `"PermissionRequest"`, który odpala się natychmiast przy każdym prompcie o potwierdzenie:

```json
"Notification": [
  {
    "matcher": "permission_prompt|elicitation_dialog",
    "hooks": [
      {
        "type": "command",
        "command": "workmux set-window-status waiting"
      }
    ]
  }
],
"PermissionRequest": [
  {
    "hooks": [
      {
        "type": "command",
        "command": "workmux set-window-status waiting"
      }
    ]
  }
],
```

(W tym samym pliku powinny pozostać też standardowe hooki z `workmux setup`: `SessionStart` → `workmux register-agent`, `UserPromptSubmit` / `PostToolUse` → `working`, `Stop` → `done`.)

### Antigravity CLI (`~/.gemini/config/hooks.json`)

`agy` nie ma jeszcze natywnego zdarzenia `PermissionRequest`/`Notification`, więc obok grupy `"workmux-status"` (tworzonej przez `workmux setup`) dodaj osobną grupę `"workmux-waiting"` — nie nadpisuje to domyślnej grupy i przeżywa ponowne uruchomienie `workmux setup`:

```json
{
  "workmux-status": {
    "PreInvocation": [
      {
        "command": "workmux register-agent >/dev/null 2>&1 || true; printf '{}\\n'",
        "type": "command"
      },
      {
        "command": "workmux set-window-status working >/dev/null 2>&1 || true; printf '{}\\n'",
        "type": "command"
      }
    ],
    "Stop": [
      {
        "command": "workmux set-window-status done >/dev/null 2>&1 || true; printf '{}\\n'",
        "type": "command"
      }
    ]
  },
  "workmux-waiting": {
    "PreToolUse": [
      {
        "matcher": "ask_question",
        "hooks": [
          {
            "type": "command",
            "command": "workmux set-window-status waiting >/dev/null 2>&1 || true; printf '{}\\n'"
          }
        ]
      },
      {
        "matcher": "run_command",
        "hooks": [
          {
            "type": "command",
            "command": "grep -q '\"BypassSandbox\"[[:space:]]*:[[:space:]]*true' && workmux set-window-status waiting >/dev/null 2>&1 || true; printf '{}\\n'"
          }
        ]
      }
    ],
    "PostToolUse": [
      {
        "matcher": "ask_question|run_command",
        "hooks": [
          {
            "type": "command",
            "command": "workmux set-window-status working >/dev/null 2>&1 || true; printf '{}\\n'"
          }
        ]
      }
    ]
  }
}
```

### Codex i Gemini CLI

`workmux setup` instaluje obsługę `waiting` automatycznie:
- **Codex** (`~/.codex/hooks.json`): `PermissionRequest` → `workmux set-window-status waiting` (wymaga `[features]\nhooks = true` w `~/.codex/config.toml`).
- **Gemini CLI** (`~/.gemini/settings.json`): `Notification` (`matcher: "ToolPermission"`) → `workmux set-window-status waiting`.

---

## Przeładowanie i weryfikacja

Po zastosowaniu zmian wykonaj na docelowym użytkowniku:

```bash
# 1. Przeładuj tmuxa
tmux source-file ~/.tmux.conf

# 2. Przeładuj Kitty (macOS / Linux)
pkill -USR1 -x kitty

# 3. Zrestartuj daemon sidebara (wczytuje status_icons przy starcie)
workmux sidebar off && workmux sidebar on
```

Na koniec zrestartuj otwarte sesje Claude Code / `agy` — nowe hooki są ładowane przy starcie sesji.
