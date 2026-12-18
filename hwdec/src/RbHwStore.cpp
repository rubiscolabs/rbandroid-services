// The Codec2 component store of Rubisco's hardware decoders. Shape of AOSP's example service (frameworks/av/media/codec2/hal/services/vendor.cpp,
// Apache-2.0): a C2ComponentStore with the ion/dmabuf usage parameters, plus the list of our components.
#define LOG_TAG "RbHwStore"
#include <log/log.h>
#include <media/stagefright/foundation/MediaDefs.h>

#include <C2Config.h>
#include <atomic>

#include "C2RbV4l2Dec.h"
#include "RbHwStore.h"

namespace android {

std::shared_ptr<C2ComponentInterface> CreateRbV4l2DecInterface(const C2RbV4l2Dec::Spec& spec, const std::shared_ptr<C2ReflectorHelper>& helper, c2_node_id_t id);
std::shared_ptr<C2Component> CreateRbV4l2Dec(const C2RbV4l2Dec::Spec& spec, const std::shared_ptr<C2ReflectorHelper>& helper, c2_node_id_t id);

namespace {

class StoreImpl : public C2ComponentStore {
public:
    StoreImpl() : mReflectorHelper(std::make_shared<C2ReflectorHelper>()), mInterface(mReflectorHelper) {
        for (const auto& spec : C2RbV4l2Dec::specs()) {
            auto t = std::make_shared<C2Component::Traits>();
            t->name = spec.name;
            t->domain = C2Component::DOMAIN_VIDEO;
            t->kind = C2Component::KIND_DECODER;
            t->rank = 0x100;  // ahead of the software components (c2.android.*: 0x200)
            t->mediaType = spec.mime;
            mTraits.push_back(t);
        }
    }
    ~StoreImpl() override = default;

    C2String getName() const override { return "rubisco-v4l2"; }

    c2_status_t createComponent(C2String name, std::shared_ptr<C2Component>* const component) override {
        if (RbHwBreaker::tripped()) return C2_NOT_FOUND;   // only when the opt-in breaker is open
        for (const auto& spec : C2RbV4l2Dec::specs()) {
            if (name == spec.name) {
                *component = CreateRbV4l2Dec(spec, mReflectorHelper, ++mNodeId);
                return *component ? C2_OK : C2_NO_MEMORY;
            }
        }
        return C2_NOT_FOUND;
    }

    c2_status_t createInterface(C2String name, std::shared_ptr<C2ComponentInterface>* const interface) override {
        for (const auto& spec : C2RbV4l2Dec::specs()) {
            if (name == spec.name) {
                *interface = CreateRbV4l2DecInterface(spec, mReflectorHelper, ++mNodeId);
                return *interface ? C2_OK : C2_NO_MEMORY;
            }
        }
        return C2_NOT_FOUND;
    }

    std::vector<std::shared_ptr<const C2Component::Traits>> listComponents() override {
        std::vector<std::shared_ptr<const C2Component::Traits>> v;
        if (RbHwBreaker::tripped()) return v;   // only when the opt-in breaker is open
        for (auto& t : mTraits) v.push_back(t);
        return v;
    }

    c2_status_t copyBuffer(std::shared_ptr<C2GraphicBuffer>, std::shared_ptr<C2GraphicBuffer>) override { return C2_OMITTED; }

    c2_status_t query_sm(const std::vector<C2Param*>& stackParams, const std::vector<C2Param::Index>& heapParamIndices,
                         std::vector<std::unique_ptr<C2Param>>* const heapParams) const override {
        return mInterface.query(stackParams, heapParamIndices, C2_MAY_BLOCK, heapParams);
    }
    c2_status_t config_sm(const std::vector<C2Param*>& params, std::vector<std::unique_ptr<C2SettingResult>>* const failures) override {
        return mInterface.config(params, C2_MAY_BLOCK, failures);
    }
    std::shared_ptr<C2ParamReflector> getParamReflector() const override { return mReflectorHelper; }
    c2_status_t querySupportedParams_nb(std::vector<std::shared_ptr<C2ParamDescriptor>>* const params) const override {
        return mInterface.querySupportedParams(params);
    }
    c2_status_t querySupportedValues_sm(std::vector<C2FieldSupportedValuesQuery>& fields) const override {
        return mInterface.querySupportedValues(fields, C2_MAY_BLOCK);
    }

private:
    class Interface : public C2InterfaceHelper {
    public:
        explicit Interface(const std::shared_ptr<C2ReflectorHelper>& helper) : C2InterfaceHelper(helper) {
            setDerivedInstance(this);
            addParameter(DefineParam(mIonUsageInfo, "ion-usage")
                             .withDefault(new C2StoreIonUsageInfo())
                             .withFields({C2F(mIonUsageInfo, usage).flags({C2MemoryUsage::CPU_READ | C2MemoryUsage::CPU_WRITE}),
                                          C2F(mIonUsageInfo, capacity).inRange(0, UINT32_MAX, 1024),
                                          C2F(mIonUsageInfo, heapMask).any(),
                                          C2F(mIonUsageInfo, allocFlags).flags({}),
                                          C2F(mIonUsageInfo, minAlignment).equalTo(0)})
                             .withSetter(SetIonUsage)
                             .build());
            addParameter(DefineParam(mDmaBufUsageInfo, "dmabuf-usage")
                             .withDefault(C2StoreDmaBufUsageInfo::AllocShared(128))
                             .withFields({C2F(mDmaBufUsageInfo, m.usage).flags({C2MemoryUsage::CPU_READ | C2MemoryUsage::CPU_WRITE}),
                                          C2F(mDmaBufUsageInfo, m.capacity).inRange(0, UINT32_MAX, 1024),
                                          C2F(mDmaBufUsageInfo, m.allocFlags).flags({}),
                                          C2F(mDmaBufUsageInfo, m.heapName).any()})
                             .withSetter(SetDmaBufUsage)
                             .build());
        }

    private:
        static C2R SetIonUsage(bool, C2P<C2StoreIonUsageInfo>& me) {
            me.set().heapMask = ~0;
            me.set().allocFlags = 0;
            me.set().minAlignment = 0;
            return C2R::Ok();
        }
        static C2R SetDmaBufUsage(bool, C2P<C2StoreDmaBufUsageInfo>& me) {
            strncpy(me.set().m.heapName, "system", me.v.flexCount());
            me.set().m.allocFlags = 0;
            return C2R::Ok();
        }
        std::shared_ptr<C2StoreIonUsageInfo> mIonUsageInfo;
        std::shared_ptr<C2StoreDmaBufUsageInfo> mDmaBufUsageInfo;
    };

    std::shared_ptr<C2ReflectorHelper> mReflectorHelper;
    Interface mInterface;
    std::vector<std::shared_ptr<C2Component::Traits>> mTraits;
    std::atomic<c2_node_id_t> mNodeId{0};
};

}  // namespace

std::shared_ptr<C2ComponentStore> CreateRbHwComponentStore() { return std::make_shared<StoreImpl>(); }

}  // namespace android
