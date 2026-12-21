// Loads the compiled RustBook app (Rust → WebAssembly).
import init from '/pkg/rustbook_web.js';

init().catch((error) => {
  console.error('Could not start RustBook:', error);
});
