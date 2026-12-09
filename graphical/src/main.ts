import { bootstrapApplication } from '@angular/platform-browser';
import { WorkspaceComponent } from './workspace.component';

bootstrapApplication(WorkspaceComponent).catch((error: unknown) => {
  console.error('Could not start Syncjetty workspace', error);
  document.body.textContent = 'Could not start Syncjetty. Close this window and reopen the graphical workspace. The background engine is independent of this window.';
});
