const {contextBridge, ipcRenderer} = require('electron');
contextBridge.exposeInMainWorld('tracer', {
  status: () => ipcRenderer.invoke('status'),
  pause: (id, value) => ipcRenderer.invoke('pause', id, value),
  desktop: () => ipcRenderer.invoke('desktop'),
  onDesktop: callback => ipcRenderer.on('desktop', (_, value) => callback(value))
});
