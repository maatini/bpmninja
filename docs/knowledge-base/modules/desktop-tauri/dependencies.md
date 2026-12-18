# desktop-tauri — Dependencies

## Outbound

| Dependency | Type | Purpose |
|-----------|------|---------|
| engine-server | HTTP REST | All BPMN operations via Tauri command proxy |
| engine-server | SSE | `/api/events` for real-time state updates |
| @tauri-apps/api | npm | Tauri bridge (invoke, events) |
| bpmn-js + bpmn-js-properties-panel | npm | BPMN diagram editor and properties panel |
| camunda-bpmn-moddle | npm | Camunda namespace moddle extensions |
| React 19 | npm | UI framework |
| @radix-ui/* | npm | UI primitives (dialog, tabs, accordion, select, scroll-area, toast, label) |
| Tailwind CSS 4 | npm | Utility-first styling |
| shadcn/ui | npm | Component library built on Radix |
| lucide-react | npm | Icons |
| react-markdown | npm | Markdown rendering (log entries, etc.) |
| xml-formatter | npm | BPMN XML formatting for display |
| Tauri 2.13 (src-tauri) | Cargo | Native shell, window management, file dialogs |

## Inbound

| Caller | How | For |
|--------|-----|-----|
| End users | Desktop app window | BPMN modeling, instance tracking, monitoring |
| CI (GitHub Actions) | Playwright tests | 52 E2E tests |

## Architecture Diagram

```mermaid
graph TD
    subgraph "desktop-tauri"
        subgraph "Frontend (React)"
            App["App.tsx<br>7 tabs"]
            Modeler["ModelerPage<br>bpmn-js"]
            Instances["InstancesPage<br>live list"]
            Monitor["MonitoringPage<br>stats + logs"]
            Tasks["PendingTasksPage<br>user + service"]
            Incidents["IncidentsPage<br>retry/resolve"]
            Settings["SettingsPage<br>API config"]
        end
        
        subgraph "Bridge"
            TauriAPI["src/shared/lib/tauri.ts<br>typed command wrappers"]
            TauriCmd["src-tauri/<br>Rust commands"]
        end
        
        subgraph "SSE Listener"
            SSE["Background task<br>SSE → Tauri events"]
        end
    end
    
    subgraph "engine-server :8081"
        REST["REST API"]
        SSESrv["/api/events"]
    end
    
    App --> Modeler
    App --> Instances
    App --> Monitor
    App --> Tasks
    App --> Incidents
    App --> Settings
    App --> TauriAPI
    TauriAPI --> TauriCmd
    TauriCmd --> REST
    SSE --> SSESrv
    SSE --> App
```

## Key npm Dependencies

| Package | Version | Purpose |
|---------|---------|---------|
| bpmn-js | ^18.33.1 | BPMN 2.0 diagram renderer and editor |
| bpmn-js-properties-panel | ^5.65.3 | Properties panel for bpmn-js |
| camunda-bpmn-moddle | ^8.0.2 | Camunda extension elements moddle |
| react | ^19.3.1 | UI framework |
| react-dom | ^19.3.1 | DOM renderer (must match the `react` version exactly) |
| @tauri-apps/api | 2.13.0 | Tauri frontend API |
| @tauri-apps/plugin-dialog | 2.9.0 | File open/save dialogs |
| @tauri-apps/plugin-fs | 2.8.0 | Filesystem access |
| tailwindcss | ^4.3.3 | CSS framework |
