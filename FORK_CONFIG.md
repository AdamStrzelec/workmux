# Konfiguracja środowiska pod `workmux` (sidebar, skróty, statusy `waiting`)

Dokument opisuje lokalne zmiany w plikach konfiguracyjnych poza repozytorium `workmux` (tmux, Kitty, `workmux`, Claude Code, Antigravity CLI), tak aby łatwo odtworzyć je na innym użytkowniku lub maszynie po zainstalowaniu forka (`AdamStrzelec/workmux`, branch `adam`).

## Szybka checklista wdrożenia na nowym userze

1. Zainstaluj `workmux` z brancha `adam` i uruchom `workmux setup` (rejestruje bazowe hooki dla wykrytych agentów).
2. Zaktualizuj 5 plików opisanych poniżej:
   - `~/.config/workmux/config.yaml` — żółty trójkąt dla statusu `waiting`
   - `~/.tmux.conf` — skróty do agentów, sidebara i dashboardu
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
```

> Zakończenie `#[fg=default,nobold]` zapobiega rozlewaniu się koloru na dalszą część nazwy okna w pasku statusu tmuxa.

---

## 2. `tmux` — skróty do agentów, sidebara i dashboardu

Plik: `~/.tmux.conf`, sekcja **po** wszystkim, co ustawia `M-h`/`M-j`/`M-k`/`M-l`.

### Bez prefiksu

| macOS / Kitty | Linux / tmux | Działanie |
| --- | --- | --- |
| `Cmd+j` / `Cmd+k` | `Alt+j` / `Alt+k` | W Neovimie chodzi po splitach. Przy pionowym podziale przechodzi na panel niżej / wyżej, a na krawędzi okna przełącza na następnego / poprzedniego agenta z sidebara. |
| `Cmd+h` / `Cmd+l` | `Alt+h` / `Alt+l` | Panel lub okno w lewo / prawo, z pominięciem sidebara. |
| `Cmd+s` | `Alt+s` | Skok do sidebara i z powrotem. |
| `Cmd+Shift+s` | `Alt+Shift+s` | Pokazuje lub ukrywa sidebar w tej sesji. |

Strzałek z `Alt` celowo nie ma: zostają dla aplikacji w panelu.

### Po prefiksie (`Ctrl+b`)

| Skrót | Działanie |
| --- | --- |
| `Ctrl+d` / `Ctrl+w` / `Ctrl+a` | Dashboard: domyślna zakładka / Worktrees / Agents |
| `Ctrl+t` | Pokaż / ukryj sidebar |
| `Ctrl+f` | Filtr agentów w sidebarze |
| `Ctrl+j` / `Ctrl+k` | Następny / poprzedni agent |
| `Ctrl+l` | Agent, który skończył lub czeka |
| `Tab` | Poprzedni agent; działa po skoku z dashboardu, nie po skokach z sidebara |

### Fragment do `~/.tmux.conf`

```tmux
# workmux dashboard (popup pełnoekranowy): prefix+C-d = domyślna zakładka, C-w = worktrees, C-a = agents
bind C-d display-popup -d "#{pane_current_path}" -h 100% -w 100% -E "$HOME/.cargo/bin/workmux dashboard"
bind C-w display-popup -d "#{pane_current_path}" -h 100% -w 100% -E "$HOME/.cargo/bin/workmux dashboard --tab worktrees"
bind C-a display-popup -d "#{pane_current_path}" -h 100% -w 100% -E "$HOME/.cargo/bin/workmux dashboard --tab agents"

# workmux bez dashboardu: sidebar i skoki między agentami (-r = można powtarzać bez Ctrl+b)
bind C-t run-shell "TMUX_PANE=#{pane_id} $HOME/.cargo/bin/workmux sidebar"
bind Tab run-shell "$HOME/.cargo/bin/workmux last-agent"
bind C-l run-shell "$HOME/.cargo/bin/workmux last-done"
bind -r C-j run-shell "TMUX_PANE=#{pane_id} $HOME/.cargo/bin/workmux sidebar next"
bind -r C-k run-shell "TMUX_PANE=#{pane_id} $HOME/.cargo/bin/workmux sidebar prev"
bind C-f run-shell "TMUX_PANE=#{pane_id} $HOME/.cargo/bin/workmux sidebar filter"

# workmux bez prefiksu (Alt, a w Kitty na Macu Cmd).
# Alt+j/k: vim -> panel niżej/wyżej -> na krawędzi okna następny/poprzedni agent z sidebara.
# Alt+h/l: lewo / prawo, na krawędzi sąsiednie okno; omija sidebar (także po wejściu do okna, w którym był aktywny).
# Alt+s: skok do sidebara i z powrotem. Alt+Shift+s: pokaż/ukryj sidebar. Strzałki celowo pominięte.
%hidden WM_VIM="#{&&:#{@pane-is-vim},#{m:*vim,#{pane_current_command}}}"
%hidden WM_BAR="#{==:#{@workmux_role},sidebar}"
bind -n M-h if -F "$WM_VIM" { send-keys M-h } { if -F "#{pane_at_left}" { previous-window ; if -F "$WM_BAR" { select-pane -R } } { select-pane -L ; if -F "$WM_BAR" { last-pane ; previous-window ; if -F "$WM_BAR" { select-pane -R } } } }
bind -n M-l if -F "$WM_VIM" { send-keys M-l } { if -F "#{pane_at_right}" { next-window ; if -F "$WM_BAR" { select-pane -R } } { select-pane -R } }
bind -n M-j if -F "$WM_VIM" { send-keys M-j } { if -F "#{&&:#{pane_at_bottom},#{!=:#{@workmux_sidebar_agents},}}" { run-shell -b "TMUX_PANE=#{pane_id} $HOME/.cargo/bin/workmux sidebar next" } { select-pane -D } }
bind -n M-k if -F "$WM_VIM" { send-keys M-k } { if -F "#{&&:#{pane_at_top},#{!=:#{@workmux_sidebar_agents},}}" { run-shell -b "TMUX_PANE=#{pane_id} $HOME/.cargo/bin/workmux sidebar prev" } { select-pane -U } }
bind -n M-s if -F "$WM_BAR" { last-pane } { select-pane -t "{left}" }
bind -n M-S run-shell -b "TMUX_PANE=#{pane_id} $HOME/.cargo/bin/workmux sidebar"
# to samo Alt+Shift+s w kodowaniu CSI u (tak wysyła je część terminali, m.in. Kitty)
bind -n M-S-s run-shell -b "TMUX_PANE=#{pane_id} $HOME/.cargo/bin/workmux sidebar"
```

**Uwagi:**
- `TMUX_PANE=#{pane_id}` przekazuje panel, z którego wciśnięto skrót. Bez tego przy kilku sesjach workmux może wybrać inną.
- Przełączanie agentów wymaga włączonego sidebara: to on publikuje ich listę w opcji `@workmux_sidebar_agents`.
- Skróty z dokumentacji upstreamu mogą kolidować: `Ctrl+s` z zapisem tmux-resurrect, a `l` i `L` z ostatnim oknem i ostatnią sesją.
- Sidebar pokazuje pamięć okna i serwery dev przy każdym agencie, a na dole pamięć całego konta. Klawisz `m` w sidebarze otwiera menu, w którym włączasz i wyłączasz każdą z tych informacji (spacja przełącza, `Esc` zamyka).
- To samo można ustawić w globalnym `~/.config/workmux/config.yaml` kluczem `sidebar.info`; wybór z menu ma pierwszeństwo. `cleanup.max_dev_servers` to liczba serwerów dev, powyżej której sidebar ostrzega. Niczego przy tym nie zamyka.
- W Neovimie klawisze obsługuje `smart-splits.nvim`, więc `Alt+h` na lewej krawędzi może wejść do sidebara, a `Alt+j`/`Alt+k` nie przełączą agentów.

---

## 3. `Kitty` (macOS) — mapowanie `Cmd` na `Alt`

Plik: `~/.config/kitty/kitty.conf`

Upewnij się, że w sekcji klawiszy masz poniższe mapowania (`cmd+s` zamiast wcześniejszego `cmd+b`):

```conf
map cmd+h        send_key alt+h
map cmd+j        send_key alt+j
map cmd+k        send_key alt+k
map cmd+l        send_key alt+l

# Cmd+s -> Alt+s (tmux M-s: toggle focus sidebar <-> terminal; zamiast cmd+b)
# Cmd+Shift+s -> ESC+S (tmux M-S: włącz / wyłącz sidebar; send_text zamiast send_key,
# bo send_key alt+shift+s wysyła CSI 115;4u zamiast \x1bS przy term=xterm-256color)
map cmd+s        send_key alt+s
map cmd+shift+s  send_text all \x1bS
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
