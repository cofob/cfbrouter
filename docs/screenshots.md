# cfbrouter screenshots

These screenshots use a temporary server and a test model. The desktop app runs on Linux. Windows also has an optional update checker. macOS uses the system menu bar.

## Desktop agent

The main panel shows when the PC is ready and which models are loaded. Pause lets the active request finish within the grace period. Stop now interrupts it immediately.

![Agent ready with a loaded chat model](agent.png)
![Paused agent with no models loaded](paused.png)

### First run

With no profiles, the desktop app looks for local models while you connect. These screenshots use a test Ollama server.

![Connect to the server or choose local models first](wizard.png)
![Choose chat and embedding models with individual GPU requirements](discovery.png)
![Review idle and load limits before saving](idle-policy.png)

### Connect a PC

![Server URL and browser or invitation sign-in](desktop.png)

### Settings

![General settings and autostart](settings.png)
![Idle time, CPU, GPU and memory thresholds](resources.png)
![Model profiles](models.png)
![Ollama settings](ollama.png)

## Web dashboard

![Local password sign-in](sign-in.png)
![Queue statistics and status breakdown](dashboard.png)
![Filtering requests in dark mode](jobs.png)
