#pragma once
#include <C2Component.h>
#include <util/C2InterfaceHelper.h>
namespace android {
// the Codec2 component store of the hardware decoders: lists and creates the components of hwdec/src
std::shared_ptr<C2ComponentStore> CreateRbHwComponentStore();
}
