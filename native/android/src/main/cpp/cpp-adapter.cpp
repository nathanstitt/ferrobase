#include <jni.h>
#include <fbjni/fbjni.h>
#include "FerrobaseNativeOnLoad.hpp"

// System.loadLibrary("FerrobaseNative") calls this. It registers the JNI parts of all the hybrid objects.
JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM* vm, void*) {
    return facebook::jni::initialize(vm, []() { margelo::nitro::ferrobase::registerAllNatives(); });
}
