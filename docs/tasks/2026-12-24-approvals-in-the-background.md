---
status: done
---

# Approvals that arrive in the background

## Specs

- [Agents and terminal](../specs/agents-and-terminal.md)

## Problem Statement

An Agent's request that needs an Approval opens a dialog in sqlr, but nothing tells the person when sqlr is in the background, which is the usual case: they are looking at the Agent. The request times out after 60 seconds and the Agent reads a denial nobody gave.

## Solution

- A request that arrives while the window is not focused brings sqlr to the front.
- The Dock or taskbar asks for attention too, in case the system refuses the focus, until no request is left.
- Typing is ignored for one second after the window comes forward.

## User Stories

1. As a person working in the Agent's terminal, I want sqlr to come forward when the Agent needs my Approval, so that I can answer before it times out.
2. As a person who minimized or hid sqlr, I want the same, so that the request is not lost.
3. As a person typing in another app, I want my keys not to answer the dialog that just appeared.
4. As a person who leaves sqlr with a request open, I want it not to come back for the same request.

## Implementation Decisions

- **`approval_alert.rs` in `sqlr-app`.** `queue_approval` marks the arrival and `agents_tick` acts on it, because `logic` also runs while the window is hidden and `ui` does not.
- **Focus** is read from the viewport's own flag, which is refreshed on every tick, hidden or not.
- **Commands:** `Minimized(false)` when minimized, `RequestUserAttention(Critical)`, `Focus`; `RequestUserAttention(Reset)` when the queue empties.
- **macOS** calls AppKit for the Dock request and the activation: winit cannot cancel a Dock request, does not raise a hidden app, and leaves the window covered when macOS refuses the activation, as it did in a trial with another app in use. `orderFrontRegardless` puts the window above the others in every case. This applies only with the native menu installed, so tests never touch the Dock.
- **Key guard:** the raw input hook drops key presses, text, IME and clipboard events for one second.

## Testing Decisions

- `agents_ui.rs` drives `SqlrApp::logic` through `Context::run_logic`, as eframe does for a hidden window, and checks the window commands: once per request, none when focused, restore when minimized, reset when the queue empties, and the key guard.
- The AppKit calls are checked by hand on macOS with the window behind another app, minimized and hidden.

## Out of Scope

- System notifications and a setting to turn this off.
- The person's own confirmations, which only open while they use the window.
