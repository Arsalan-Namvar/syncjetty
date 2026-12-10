import { bootstrapApplication } from '@angular/platform-browser';
import { isDevMode } from '@angular/core';
import { GlassPrototypePreviewComponent } from './glass-workspace.prototype';
import { WorkspaceComponent } from './workspace.component';

// Browser-only preview never creates the engine-connected workspace or its services.
const preview = isDevMode() && new URL(location.href).searchParams.has('variant') && !window.syncjetty;
bootstrapApplication(preview ? GlassPrototypePreviewComponent : WorkspaceComponent).catch((error: unknown) => {
  console.error('Could not start Syncjetty workspace', error);
  document.body.textContent = 'Could not start Syncjetty. Close this window and reopen the graphical workspace. The background engine is independent of this window.';
});
