cmake_minimum_required(VERSION 3.14)
project(autoware_system_designer)

set(CMAKE_EXPORT_COMPILE_COMMANDS ON)

find_package(ament_cmake REQUIRED)
find_package(ament_cmake_python REQUIRED)
find_package(Python3 REQUIRED COMPONENTS Interpreter)

# Install Python package
ament_python_install_package(${PROJECT_NAME})

# awsd, the builder: built by cargo for the machine the build runs on, with the crate versions Cargo.lock holds.
# cargo decides what is out of date, so the target runs on every build.
find_program(CARGO_EXECUTABLE cargo REQUIRED)
set(AWSD_CARGO_TARGET_DIR "${CMAKE_CURRENT_BINARY_DIR}/cargo")
add_custom_target(awsd ALL
  COMMAND ${CMAKE_COMMAND} -E env CARGO_TARGET_DIR=${AWSD_CARGO_TARGET_DIR}
    ${CARGO_EXECUTABLE} build --release --locked
      --manifest-path ${CMAKE_CURRENT_SOURCE_DIR}/rust/Cargo.toml
      --package awsd-cli
  BYPRODUCTS "${AWSD_CARGO_TARGET_DIR}/release/awsd"
  COMMENT "Building awsd with cargo"
  VERBATIM
)
install(
  PROGRAMS "${AWSD_CARGO_TARGET_DIR}/release/awsd"
  DESTINATION lib/${PROJECT_NAME}
)

# The macros of this package, called in this build tree, run the binary built here and wait for it.
set(autoware_system_designer_AWSD_EXECUTABLE "${AWSD_CARGO_TARGET_DIR}/release/awsd")
set(autoware_system_designer_AWSD_TARGET awsd)
include(cmake/autoware_system_designer_awsd.cmake)
include(cmake/autoware_system_designer_build_deploy.cmake)
include(cmake/autoware_system_designer_generate_launcher.cmake)
include(cmake/autoware_system_designer_generate_param_files.cmake)
include(cmake/autoware_system_designer_parameter.cmake)

# Install scripts to share directory
install(
  DIRECTORY script/
  DESTINATION share/${PROJECT_NAME}/script
  USE_SOURCE_PERMISSIONS
)

if(BUILD_TESTING)
  find_package(ament_cmake_pytest REQUIRED)
  ament_add_pytest_test(${PROJECT_NAME}_pytest test)
endif()

ament_package(
  CONFIG_EXTRAS "autoware_system_designer-extras.cmake"
)

install(
  DIRECTORY cmake
  DESTINATION share/${PROJECT_NAME}
)
