cmake_minimum_required(VERSION 3.25)
project(Kaleidoscope LANGUAGES C CXX)

set(CMAKE_C_STANDARD 23)
set(CMAKE_C_STANDARD_REQUIRED ON)
set(CMAKE_CXX_STANDARD 26)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_EXPORT_COMPILE_COMMANDS ON)

find_package(LLVM REQUIRED CONFIG)

message(STATUS "Found LLVM ${LLVM_PACKAGE_VERSION}")
message(STATUS "Using LLVMConfig.cmake in: ${LLVM_DIR}")

include_directories(${LLVM_INCLUDE_DIRS})
separate_arguments(LLVM_DEFINITIONS_LIST NATIVE_COMMAND ${LLVM_DEFINITIONS})
add_definitions(${LLVM_DEFINITIONS_LIST})

add_executable(kaleidoscope kaleidoscope.cpp)

llvm_map_components_to_libnames(llvm_libs
  Core
  ExecutionEngine
  InstCombine
  Object
  OrcJIT
  Passes          # PassBuilder, StandardInstrumentations
  ScalarOpts      # GVN, Reassociate, SimplifyCFG
  Support
  TargetParser
  TransformUtils
  native
)

target_link_libraries(kaleidoscope PRIVATE ${llvm_libs})

# Let JIT'd code find functions defined in the program (putchard, printd)
set_target_properties(kaleidoscope PROPERTIES ENABLE_EXPORTS ON)
