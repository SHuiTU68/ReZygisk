include ../common.mk

ARCHS = arm64-v8a armeabi-v7a x86 x86_64

CARGO ?= cargo
CARGO_FLAGS = $(if $(filter release,$(BUILD_TYPE)),--release,)
PROFILE_DIR = $(if $(filter release,$(BUILD_TYPE)),release,debug)

OBJ_ROOT = $(BUILD_DIR)/obj/$(BUILD_TYPE)/treat_wheel
CARGO_TARGET_DIR = $(OBJ_ROOT)/cargo

RUST_INPUTS = Cargo.toml Cargo.lock build.rs \
        $(shell find src -type f | sort) \
        $(shell find .cargo -type f | sort)

all: $(foreach arch,$(ARCHS),$(OBJ_ROOT)/$(arch)/.rust.done)
	@mkdir -p $(OBJ_ROOT)
	@touch $(OBJ_ROOT)/.done

$(OBJ_ROOT)/%/.rust.done: $(RUST_INPUTS)
	@set -e; \
	case "$*" in \
		arm64-v8a) cargo_target=aarch64-linux-android; linker_env=CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER; linker_prefix=aarch64-linux-android;; \
		armeabi-v7a) cargo_target=armv7-linux-androideabi; linker_env=CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER; linker_prefix=armv7a-linux-androideabi;; \
		x86) cargo_target=i686-linux-android; linker_env=CARGO_TARGET_I686_LINUX_ANDROID_LINKER; linker_prefix=i686-linux-android;; \
		x86_64) cargo_target=x86_64-linux-android; linker_env=CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER; linker_prefix=x86_64-linux-android;; \
		*) echo "Unsupported architecture: $*"; exit 1;; \
	esac; \
	linker="$(TOOLCHAIN)/bin/$${linker_prefix}$(API_LEVEL)-clang"; \
	echo "Building Treat Wheel (Rust) for $* ($$cargo_target)"; \
	env CARGO_TARGET_DIR="$(CARGO_TARGET_DIR)" "$$linker_env=$$linker" \
		$(CARGO) build --offline --target "$$cargo_target" $(CARGO_FLAGS); \
	mkdir -p "$(OBJ_ROOT)/$*"; \
	cp "$(CARGO_TARGET_DIR)/$$cargo_target/$(PROFILE_DIR)/libtreatwheel.so" "$(OBJ_ROOT)/$*/treatwheel.so"; \
	cp "$(CARGO_TARGET_DIR)/$$cargo_target/$(PROFILE_DIR)/treat-wheel" "$(OBJ_ROOT)/$*/treat-wheel"; \
	touch "$(OBJ_ROOT)/$*/.rust.done"

.PHONY: all
