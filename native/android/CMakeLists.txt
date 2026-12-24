cmake_minimum_required(VERSION 3.22)
project(FerrobaseNative CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

add_library(FerrobaseNative SHARED src/main/cpp/cpp-adapter.cpp)

# Written by nitrogen: it adds the generated sources, finds fbjni, ReactAndroid and NitroModules, and links them.
include(${CMAKE_SOURCE_DIR}/../nitrogen/generated/android/FerrobaseNative+autolinking.cmake)

target_link_libraries(FerrobaseNative android log)
