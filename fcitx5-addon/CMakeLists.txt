cmake_minimum_required(VERSION 3.16)
project(aqelio-fcitx5 LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 20) # fcitx5 5.1.x headers use std::ranges/std::span
set(CMAKE_CXX_STANDARD_REQUIRED ON)

# Build deps (Arch): fcitx5, extra-cmake-modules, cmake, make
# (fcitx5 ships headers + its CMake config; ECM provides ECMSetupVersion etc.)
find_package(ECM REQUIRED NO_MODULE)
list(APPEND CMAKE_MODULE_PATH ${ECM_MODULE_PATH})
find_package(Fcitx5Core REQUIRED)

include(GenerateExportHeader)

set(AQELIO_VERSION "0.1.0")

# Same shape as fcitx5's own modules/clipboard: add_fcitx5_addon() creates the
# shared library, links Fcitx5::Core and installs it into the addon dir.
add_fcitx5_addon(aqelio-fcitx5)
target_sources(aqelio-fcitx5 PRIVATE
    src/aqelio.cpp
    src/factory.cpp
)
target_include_directories(aqelio-fcitx5 PRIVATE ${CMAKE_CURRENT_SOURCE_DIR}/src)

target_link_libraries(aqelio-fcitx5 PRIVATE Fcitx5::Core)

# Addon metadata (name/version/library) — installed where fcitx5 scans for
# addon descriptions.
configure_file(aqelio-fcitx5.conf.in "${CMAKE_CURRENT_BINARY_DIR}/aqelio-fcitx5.conf")
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/aqelio-fcitx5.conf"
        DESTINATION "${FCITX_INSTALL_PKGDATADIR}/addon"
        COMPONENT config)
