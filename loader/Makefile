ROOT_DIR := ..
include ../common.mk

BUILD_DIR ?= $(ROOT_DIR)/build

OBJ_ROOT = $(BUILD_DIR)/obj/$(BUILD_TYPE)/loader
OBJ_DIR = $(OBJ_ROOT)/$(ARCH)

ZKSU_VERSION ?= $(VER_NAME)-$(VER_CODE)-$(COMMIT_HASH)-$(BUILD_TYPE)

ifeq ($(BUILD_TYPE),release)
	TYPE_CFLAGS = -O3 -ffast-math -flto -Wno-unused -Wno-unused-parameter       \
				  -fvisibility=hidden -fvisibility-inlines-hidden -fno-unwind-tables \
				  -fno-asynchronous-unwind-tables -DNDEBUG
	TYPE_LDFLAGS = -Wl,--exclude-libs,ALL -Wl,--strip-all -flto
else
	TYPE_CFLAGS = -g -O0
	TYPE_LDFLAGS =
endif

LOADER_CFLAGS = -std=c18 -D_GNU_SOURCE -Wall -Wextra -fno-rtti -fno-exceptions         \
				-fno-stack-protector -fomit-frame-pointer -Wno-builtin-macro-redefined \
				'-D__FILE__=__FILE_NAME__' -DZKSU_VERSION=\"$(ZKSU_VERSION)\"

COMMON_LDFLAGS = -static-libstdc++ -Wl,--build-id=sha1 -Wl,--no-rosegment           \
				 -Wl,--no-undefined-version -Wl,--fatal-warnings -Wl,--no-undefined \
				 -Qunused-arguments -Wl,--gc-sections

COMMON_SRCS = src/common/daemon.c src/common/elf_util.c   \
			  src/common/misc.c src/common/socket_utils.c
INJECTOR_SRCS = src/injector/alloc.c src/injector/cpp_strings.c src/injector/entry.c \
				src/injector/hook.c src/injector/ptrace_clear.c
PTRACER_SRCS = src/ptracer/main.c src/ptracer/monitor.c src/ptracer/ptracer.c \
			   src/ptracer/remote_csoloader.c src/ptracer/utils.c src/ptracer/init_agent.c
CUSTOM_LINKER_SRCS = src/custom_linker/cfi.cpp src/custom_linker/interpose.cpp \
					 src/custom_linker/linker.cpp src/custom_linker/relocate.cpp \
					 src/injector/custom_linker_bridge.cpp
SYS_BRIDGE_SRCS = src/sys_bridge/agent.cpp src/sys_bridge/helper.cpp src/sys_bridge/plt_hook.cpp

COMMON_OBJS = $(patsubst src/common/%.c,$(OBJ_DIR)/common/%.o,$(COMMON_SRCS))
INJECTOR_OBJS = $(patsubst src/injector/%.c,$(OBJ_DIR)/injector/%.o,$(INJECTOR_SRCS))
PTRACER_OBJS = $(patsubst src/ptracer/%.c,$(OBJ_DIR)/ptracer/%.o,$(PTRACER_SRCS))
CUSTOM_LINKER_OBJS = $(patsubst src/%.cpp,$(OBJ_DIR)/%.o,$(CUSTOM_LINKER_SRCS))
SYS_BRIDGE_OBJS = $(patsubst src/%.cpp,$(OBJ_DIR)/%.o,$(SYS_BRIDGE_SRCS))

CXX_LOADER_CFLAGS = -std=c++20 -D_GNU_SOURCE -Wall -Wextra -fno-rtti -fno-exceptions    \
					-fno-stack-protector -fomit-frame-pointer -Wno-builtin-macro-redefined \
					'-D__FILE__=__FILE_NAME__' -DZKSU_VERSION=\"$(ZKSU_VERSION)\"

ifeq ($(BUILD_TYPE),release)
	SYS_BRIDGE_CFLAGS = -O3 -DNDEBUG -Wno-unused -Wno-unused-parameter
else
	SYS_BRIDGE_CFLAGS = -g -O0
endif

PLTI_LIB = $(BUILD_DIR)/obj/$(BUILD_TYPE)/plti/$(ARCH)/libplti.a
CSOLOADER_LIB = $(BUILD_DIR)/obj/$(BUILD_TYPE)/csoloader/$(ARCH)/libcsoloader.a

LIBCOMMON = $(OBJ_DIR)/libcommon.a
LIBZYGISK = $(OBJ_DIR)/libzygisk.so
LIBPTRACE = $(OBJ_DIR)/libzygisk_ptrace.so
SYS_BRIDGE = $(OBJ_DIR)/libsys_bridge.so
LIBZYGISK_STRIPPED = $(OBJ_DIR)/stripped/libzygisk.so
LIBPTRACE_STRIPPED = $(OBJ_DIR)/stripped/libzygisk_ptrace.so
SYS_BRIDGE_STRIPPED = $(OBJ_DIR)/stripped/libsys_bridge.so

PLTI_DIR = src/external/plti
CSOLOADER_DIR = src/external/csoloader

COMMON_INCLUDES = -Isrc/include
INJECTOR_INCLUDES = -Isrc/include -I$(PLTI_DIR)/src -I$(CSOLOADER_DIR)/include

.PHONY: all arch clean

all:
	@for arch in $(ARCHS); do                                                                                  \
		$(MAKE) BUILD_TYPE=$(BUILD_TYPE) BUILD_DIR=$(BUILD_DIR) ARCH=$$arch ZKSU_VERSION=$(ZKSU_VERSION) arch; \
	done

	@mkdir -p $(OBJ_ROOT)
	@touch $(OBJ_ROOT)/.done

arch: $(LIBZYGISK_STRIPPED) $(LIBPTRACE_STRIPPED) $(SYS_BRIDGE_STRIPPED)

clean:
	rm -rf $(BUILD_DIR)/obj/$(BUILD_TYPE)/loader
	rm -rf $(BUILD_DIR)/obj/$(BUILD_TYPE)/plti
	rm -rf $(BUILD_DIR)/obj/$(BUILD_TYPE)/csoloader

$(PLTI_LIB):
	@mkdir -p $(dir $@)
	$(MAKE) -C $(PLTI_DIR) BUILD_TYPE=$(BUILD_TYPE) ARCH=$(ARCH) \
		NDK_PATH=$(NDK_PATH) API_LEVEL=$(API_LEVEL)              \
		out=$(BUILD_DIR)/obj/$(BUILD_TYPE)/plti/$(ARCH)

$(CSOLOADER_LIB):
	@mkdir -p $(dir $@)
	$(MAKE) -C $(CSOLOADER_DIR) BUILD_TYPE=$(BUILD_TYPE) ARCH=$(ARCH) \
		NDK_PATH=$(NDK_PATH) API_LEVEL=$(API_LEVEL)                   \
		out=$(BUILD_DIR)/obj/$(BUILD_TYPE)/csoloader/$(ARCH)

$(OBJ_DIR)/common/%.o: src/common/%.c
	@mkdir -p $(dir $@)
	$(CC_ARCH) $(NDK_CFLAGS) $(LOADER_CFLAGS) $(TYPE_CFLAGS) \
		$(COMMON_INCLUDES) -fPIC -c $< -o $@

$(OBJ_DIR)/injector/%.o: src/injector/%.c
	@mkdir -p $(dir $@)
	$(CC_ARCH) $(NDK_CFLAGS) $(LOADER_CFLAGS) $(TYPE_CFLAGS) \
		$(INJECTOR_INCLUDES) -Dzygisk_EXPORTS -fPIC -c $< -o $@

$(OBJ_DIR)/ptracer/%.o: src/ptracer/%.c
	@mkdir -p $(dir $@)
	$(CC_ARCH) $(NDK_CFLAGS) $(LOADER_CFLAGS) $(TYPE_CFLAGS) \
		$(COMMON_INCLUDES) -fPIE -c $< -o $@

$(OBJ_DIR)/custom_linker/%.o: src/custom_linker/%.cpp
	@mkdir -p $(dir $@)
	$(CXX_ARCH) $(NDK_CFLAGS) $(CXX_LOADER_CFLAGS) $(TYPE_CFLAGS) \
		$(INJECTOR_INCLUDES) -Dzygisk_EXPORTS -fPIC -c $< -o $@

$(OBJ_DIR)/injector/custom_linker_bridge.o: src/injector/custom_linker_bridge.cpp
	@mkdir -p $(dir $@)
	$(CXX_ARCH) $(NDK_CFLAGS) $(CXX_LOADER_CFLAGS) $(TYPE_CFLAGS) \
		$(INJECTOR_INCLUDES) -Dzygisk_EXPORTS -fPIC -c $< -o $@

$(OBJ_DIR)/sys_bridge/%.o: src/sys_bridge/%.cpp
	@mkdir -p $(dir $@)
	$(CXX_ARCH) $(NDK_CFLAGS) $(CXX_LOADER_CFLAGS) $(SYS_BRIDGE_CFLAGS) \
		-Isrc/sys_bridge -Isrc/include -fPIC -c $< -o $@

$(LIBCOMMON): $(COMMON_OBJS)
	@mkdir -p $(dir $@)
	$(AR) rcs $@ $^

$(LIBZYGISK): $(INJECTOR_OBJS) $(CUSTOM_LINKER_OBJS) $(LIBCOMMON) $(PLTI_LIB) $(CSOLOADER_LIB)
	@mkdir -p $(dir $@)
	$(CXX_ARCH) -fPIC -shared -Wl,-soname,libzygisk.so                            \
		$(COMMON_LDFLAGS) $(TYPE_LDFLAGS) -Wl,--wrap=free -Wl,--wrap=realloc     \
		-nostartfiles $(INJECTOR_OBJS) $(CUSTOM_LINKER_OBJS) $(LIBCOMMON)         \
		$(PLTI_LIB) $(CSOLOADER_LIB) -llog -lm -o $@

$(SYS_BRIDGE): $(SYS_BRIDGE_OBJS)
	@mkdir -p $(dir $@)
	$(CXX_ARCH) -shared -Wl,-soname,libsys_bridge.so -nostdlib++ \
		-Wl,--gc-sections -Wl,--no-undefined -Wl,--build-id=sha1 \
		$(SYS_BRIDGE_OBJS) -o $@

$(LIBPTRACE): $(PTRACER_OBJS) $(LIBCOMMON)
	@mkdir -p $(dir $@)
	$(CC_ARCH) $(COMMON_LDFLAGS) $(TYPE_LDFLAGS) \
		$(PTRACER_OBJS) $(LIBCOMMON) -llog -lm -o $@

$(LIBZYGISK_STRIPPED): $(LIBZYGISK)
	@mkdir -p $(dir $@)
	cp $< $@
	$(STRIP) --strip-all $@

$(LIBPTRACE_STRIPPED): $(LIBPTRACE)
	@mkdir -p $(dir $@)
	cp $< $@
	$(STRIP) --strip-all $@

$(SYS_BRIDGE_STRIPPED): $(SYS_BRIDGE)
	@mkdir -p $(dir $@)
	cp $< $@
	$(STRIP) --strip-all $@
