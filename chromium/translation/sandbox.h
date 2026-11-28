#ifndef PETAL_TRANSLATION_SANDBOX_H_
#define PETAL_TRANSLATION_SANDBOX_H_

namespace petal::translation {

// Check containment before loading a model, and seal the Linux syscall policy
// once model files are open. Page data is accepted only after both checks.
bool PrepareSandbox();
bool SealSandbox();

}  // namespace petal::translation

#endif  // PETAL_TRANSLATION_SANDBOX_H_
