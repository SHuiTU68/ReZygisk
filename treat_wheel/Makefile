ROOT_DIR := ..
include ../common.mk

BUILD_DIR ?= $(ROOT_DIR)/build

OBJ_ROOT = $(BUILD_DIR)/obj/$(BUILD_TYPE)/treat_wheel
OBJ_DIR = $(OBJ_ROOT)/$(ARCH)

ifeq ($(BUILD_TYPE),release)
	TYPE_CFLAGS = -O3 -flto -DNDEBUG
	TYPE_LDFLAGS = -flto -Wl,--strip-all -Wl,--exclude-libs,ALL -Wl,--as-needed
else
	TYPE_CFLAGS = -O0 -g -DDEBUG
	TYPE_LDFLAGS =
endif

TW_CFLAGS = -std=c99 -D_GNU_SOURCE -fPIC -fvisibility=hidden -fvisibility-inlines-hidden \
            -Wall -Wextra -Wformat                                        \
            -Wno-unused-function -Wno-unused-parameter                      \
            -Wno-gnu-zero-variadic-macro-arguments                          \
            -Wno-gnu-statement-expression-from-macro-expansion              \
            -Wno-c2x-extensions -Wno-unused-command-line-argument

SRCS_LIB = src/lib/elf_util.c src/lib/hiding.c src/lib/main.c src/lib/rz_daemon.c src/lib/utils.c
SRCS_CMD = src/cmd/main.c src/cmd/utils.c src/lib/utils.c $(wildcard src/system_properties/src/*.c)
HEADERS = $(wildcard src/lib/*.h) $(wildcard src/cmd/*.h) $(shell find src/system_properties/include -type f 2>/dev/null)

LIB = $(OBJ_DIR)/treatwheel.so
CMD = $(OBJ_DIR)/treat-wheel

.PHONY: all arch clean

all:
	@for arch in $(ARCHS); do                                                                                  \
		$(MAKE) BUILD_TYPE=$(BUILD_TYPE) BUILD_DIR=$(BUILD_DIR) ARCH=$$arch arch;                             \
	done

	@mkdir -p $(OBJ_ROOT)
	@touch $(OBJ_ROOT)/.done

arch: $(LIB) $(CMD)

clean:
	rm -rf $(BUILD_DIR)/obj/$(BUILD_TYPE)/treat_wheel

$(LIB): $(SRCS_LIB) $(HEADERS)
	@mkdir -p $(dir $@)
	$(CC_ARCH) $(NDK_CFLAGS) $(TW_CFLAGS) $(TYPE_CFLAGS) -DIS_ZYGISK_LIB \
		$(SRCS_LIB) -llog -nostartfiles -shared -Wl,-soname,treatwheel.so \
		$(TYPE_LDFLAGS) -o $@
	$(STRIP) --strip-all $@

$(CMD): $(SRCS_CMD) $(HEADERS)
	@mkdir -p $(dir $@)
	$(CC_ARCH) $(NDK_CFLAGS) $(TW_CFLAGS) $(TYPE_CFLAGS) -DIS_CMD \
		-Isrc/system_properties/include -DUTILS_NO_SSL \
		$(SRCS_CMD) -llog $(TYPE_LDFLAGS) -o $@
	$(STRIP) --strip-all $@
