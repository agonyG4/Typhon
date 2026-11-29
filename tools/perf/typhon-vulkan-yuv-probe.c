// Standalone qualification tool. No Vulkan dependency in the compositor.
// cc tools/perf/typhon-vulkan-yuv-probe.c -o /tmp/typhon-vulkan-yuv-probe
// $(pkg-config --cflags --libs vulkan gbm libdrm egl glesv2)
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES3/gl3.h>
#include <GLES2/gl2ext.h>
#include <drm_fourcc.h>
#include <fcntl.h>
#include <gbm.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
#include <vulkan/vulkan.h>

static int has_extension(VkExtensionProperties *ext, uint32_t count,
                         const char *name) {
  for (uint32_t i = 0; i < count; i++)
    if (!strcmp(ext[i].extensionName, name))
      return 1;
  return 0;
}

static void probe_format(VkPhysicalDevice gpu, const char *name,
                         VkFormat format, VkImageUsageFlags usage,
                         VkImageCreateFlags flags) {
  VkDrmFormatModifierPropertiesListEXT list = {
      .sType = VK_STRUCTURE_TYPE_DRM_FORMAT_MODIFIER_PROPERTIES_LIST_EXT,
  };
  VkFormatProperties2 fp = {.sType = VK_STRUCTURE_TYPE_FORMAT_PROPERTIES_2,
                            .pNext = &list};
  vkGetPhysicalDeviceFormatProperties2(gpu, format, &fp);
  uint32_t capacity = list.drmFormatModifierCount;
  if (!capacity) {
    printf("%s: no DRM modifiers\n", name);
    return;
  }
  list.pDrmFormatModifierProperties =
      calloc(capacity, sizeof(*list.pDrmFormatModifierProperties));
  if (!list.pDrmFormatModifierProperties)
    return;
  vkGetPhysicalDeviceFormatProperties2(gpu, format, &fp);
  printf("%s: %u modifiers\n", name, list.drmFormatModifierCount);
  for (uint32_t i = 0; i < list.drmFormatModifierCount; i++) {
    VkDrmFormatModifierPropertiesEXT m = list.pDrmFormatModifierProperties[i];
    VkPhysicalDeviceImageDrmFormatModifierInfoEXT modifier = {
        .sType =
            VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT,
        .drmFormatModifier = m.drmFormatModifier,
        .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
    };
    VkPhysicalDeviceExternalImageFormatInfo external = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO,
        .pNext = &modifier,
        .handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
    };
    VkPhysicalDeviceImageFormatInfo2 info = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2,
        .pNext = &external,
        .format = format,
        .type = VK_IMAGE_TYPE_2D,
        .tiling = VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT,
        .usage = usage,
        .flags = flags,
    };
    VkExternalImageFormatProperties ep = {
        .sType = VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES};
    VkImageFormatProperties2 out = {
        .sType = VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2, .pNext = &ep};
    VkResult r = vkGetPhysicalDeviceImageFormatProperties2(gpu, &info, &out);
    VkExternalMemoryFeatureFlags e =
        r == VK_SUCCESS ? ep.externalMemoryProperties.externalMemoryFeatures
                        : 0;
    printf(
        "  modifier=%016llx planes=%u features=%08x result=%d import=%d "
        "export=%d dedicated=%d disjoint=%d\n",
        (unsigned long long)m.drmFormatModifier, m.drmFormatModifierPlaneCount,
        m.drmFormatModifierTilingFeatures, r,
        !!(e & VK_EXTERNAL_MEMORY_FEATURE_IMPORTABLE_BIT),
        !!(e & VK_EXTERNAL_MEMORY_FEATURE_EXPORTABLE_BIT),
        !!(e & VK_EXTERNAL_MEMORY_FEATURE_DEDICATED_ONLY_BIT),
        !!(m.drmFormatModifierTilingFeatures & VK_FORMAT_FEATURE_DISJOINT_BIT));
  }
  free(list.pDrmFormatModifierProperties);
}

// Qualification only: a tiny known pixel fixture is copied into the imported
// image and GPU output read back through EGL. Production must use asynchronous
// fences/queue ownership rather than vkQueueWaitIdle, and no CPU readback.
static int egl_check_output(struct gbm_device *gbm, struct gbm_bo *bo,
                            const unsigned expected[3]) {
  int ok = 0;
  EGLDisplay d = eglGetPlatformDisplay(EGL_PLATFORM_GBM_KHR, gbm, NULL);
  if (d == EGL_NO_DISPLAY || !eglInitialize(d, NULL, NULL))
    return 0;
  eglBindAPI(EGL_OPENGL_ES_API);
  EGLConfig config;
  EGLint count;
  EGLContext context = EGL_NO_CONTEXT;
  EGLImage image = EGL_NO_IMAGE;
  GLuint texture = 0, fbo = 0;
  int fd = -1;
  const EGLint ca[] = {EGL_RENDERABLE_TYPE, EGL_OPENGL_ES3_BIT,
                       EGL_SURFACE_TYPE, EGL_WINDOW_BIT, EGL_NONE};
  const EGLint ctx[] = {EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE};
  if (!eglChooseConfig(d, ca, &config, 1, &count) || !count)
    goto done;
  context = eglCreateContext(d, config, EGL_NO_CONTEXT, ctx);
  if (context == EGL_NO_CONTEXT ||
      !eglMakeCurrent(d, EGL_NO_SURFACE, EGL_NO_SURFACE, context))
    goto done;
  fd = gbm_bo_get_fd(bo);
  if (fd < 0)
    goto done;
  uint64_t modifier = gbm_bo_get_modifier(bo);
  EGLAttrib attr[] = {EGL_WIDTH,
                      64,
                      EGL_HEIGHT,
                      64,
                      EGL_LINUX_DRM_FOURCC_EXT,
                      DRM_FORMAT_ABGR8888,
                      EGL_DMA_BUF_PLANE0_FD_EXT,
                      fd,
                      EGL_DMA_BUF_PLANE0_OFFSET_EXT,
                      gbm_bo_get_offset(bo, 0),
                      EGL_DMA_BUF_PLANE0_PITCH_EXT,
                      gbm_bo_get_stride(bo),
                      EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT,
                      (uint32_t)modifier,
                      EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT,
                      (uint32_t)(modifier >> 32),
                      EGL_NONE};
  image = eglCreateImage(d, EGL_NO_CONTEXT, EGL_LINUX_DMA_BUF_EXT, NULL, attr);
  if (image == EGL_NO_IMAGE) {
    printf("  EGL output import error=%x\n", eglGetError());
    goto done;
  }
  PFNGLEGLIMAGETARGETTEXTURE2DOESPROC target =
      (PFNGLEGLIMAGETARGETTEXTURE2DOESPROC)eglGetProcAddress(
          "glEGLImageTargetTexture2DOES");
  if (!target)
    goto done;
  glGenTextures(1, &texture);
  glBindTexture(GL_TEXTURE_2D, texture);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
  target(GL_TEXTURE_2D, image);
  glGenFramebuffers(1, &fbo);
  glBindFramebuffer(GL_FRAMEBUFFER, fbo);
  glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D,
                         texture, 0);
  GLenum status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
  GLenum error = glGetError();
  if (status != GL_FRAMEBUFFER_COMPLETE || error != GL_NO_ERROR) {
    printf("  EGL output framebuffer=%x GLerror=%x\n", status, error);
    goto done;
  }
  uint8_t pixel[4] = {0};
  glReadPixels(31, 31, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, pixel);
  error = glGetError();
  ok = error == GL_NO_ERROR && pixel[3] == 255 &&
       abs((int)pixel[0] - (int)expected[0]) <= 1 &&
       abs((int)pixel[1] - (int)expected[1]) <= 1 &&
       abs((int)pixel[2] - (int)expected[2]) <= 1;
  printf(
      "  Vulkan->DMA-BUF->EGL pixel=%u,%u,%u,%u expected=%u,%u,%u result=%s\n",
      pixel[0], pixel[1], pixel[2], pixel[3], expected[0], expected[1],
      expected[2], ok ? "PASS" : "FAIL");
done:
  if (fbo)
    glDeleteFramebuffers(1, &fbo);
  if (texture)
    glDeleteTextures(1, &texture);
  if (image != EGL_NO_IMAGE)
    eglDestroyImage(d, image);
  if (fd >= 0)
    close(fd);
  if (context != EGL_NO_CONTEXT) {
    eglMakeCurrent(d, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    eglDestroyContext(d, context);
  }
  eglTerminate(d);
  return ok;
}

static uint32_t memory_index(VkPhysicalDeviceMemoryProperties *memory,
                             uint32_t bits, VkMemoryPropertyFlags flags) {
  for (uint32_t i = 0; i < memory->memoryTypeCount; i++)
    if ((bits & (1u << i)) &&
        (memory->memoryTypes[i].propertyFlags & flags) == flags)
      return i;
  return UINT32_MAX;
}

#define STEP(expr)                                                             \
  do {                                                                         \
    VkResult result_ = (expr);                                                 \
    if (result_ != VK_SUCCESS) {                                               \
      printf("  %s=%d\n", #expr, result_);                                     \
      goto done;                                                               \
    }                                                                          \
  } while (0)
static int
compute_roundtrip(VkDevice device, VkPhysicalDeviceMemoryProperties *memory,
                  uint32_t family, PFN_vkGetMemoryFdPropertiesKHR fd_props,
                  struct gbm_device *gbm, VkImage source, VkImageView *planes,
                  int full, int matrix, const char *spv_path) {
  int ok = 0, output_fd = -1;
  struct gbm_bo *bo = NULL;
  VkImage output = VK_NULL_HANDLE;
  VkDeviceMemory output_memory = VK_NULL_HANDLE, upload_memory = VK_NULL_HANDLE;
  VkBuffer upload = VK_NULL_HANDLE;
  VkImageView output_view = VK_NULL_HANDLE;
  VkShaderModule shader = VK_NULL_HANDLE;
  VkSampler sampler = VK_NULL_HANDLE;
  VkDescriptorSetLayout layout = VK_NULL_HANDLE;
  VkDescriptorPool pool = VK_NULL_HANDLE;
  VkPipelineLayout pipeline_layout = VK_NULL_HANDLE;
  VkPipeline pipeline = VK_NULL_HANDLE;
  VkCommandPool commands = VK_NULL_HANDLE;
  uint32_t *code = NULL;
  FILE *file = fopen(spv_path, "rb");
  if (!file) {
    perror(spv_path);
    return 0;
  }
  if (fseek(file, 0, SEEK_END)) {
    fclose(file);
    return 0;
  }
  long bytes = ftell(file);
  if (bytes <= 0 || bytes % 4 || bytes > 1024 * 1024) {
    fclose(file);
    return 0;
  }
  rewind(file);
  code = malloc((size_t)bytes);
  if (!code || fread(code, 1, (size_t)bytes, file) != (size_t)bytes) {
    free(code);
    fclose(file);
    return 0;
  }
  fclose(file);

  // The producer of the RGB destination is Vulkan; GBM supplies a shared
  // allocation.
  uint64_t modifier = UINT64_C(0x0300000000606011);
  bo = gbm_bo_create_with_modifiers2(gbm, 64, 64, DRM_FORMAT_ABGR8888,
                                     &modifier, 1, 0);
  if (!bo) {
    puts("  RGBA GBM allocation unavailable");
    goto done;
  }
  output_fd = gbm_bo_get_fd(bo);
  if (output_fd < 0)
    goto done;
  VkSubresourceLayout plane = {.offset = gbm_bo_get_offset(bo, 0),
                               .rowPitch = gbm_bo_get_stride(bo)};
  VkImageDrmFormatModifierExplicitCreateInfoEXT mod = {
      .sType =
          VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_EXPLICIT_CREATE_INFO_EXT,
      .drmFormatModifier = gbm_bo_get_modifier(bo),
      .drmFormatModifierPlaneCount = 1,
      .pPlaneLayouts = &plane};
  VkExternalMemoryImageCreateInfo external = {
      .sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
      .pNext = &mod,
      .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
  VkImageCreateInfo image = {.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                             .pNext = &external,
                             .imageType = VK_IMAGE_TYPE_2D,
                             .format = VK_FORMAT_R8G8B8A8_UNORM,
                             .extent = {64, 64, 1},
                             .mipLevels = 1,
                             .arrayLayers = 1,
                             .samples = VK_SAMPLE_COUNT_1_BIT,
                             .tiling = VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT,
                             .usage = VK_IMAGE_USAGE_STORAGE_BIT,
                             .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
                             .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED};
  STEP(vkCreateImage(device, &image, NULL, &output));
  VkMemoryRequirements req;
  vkGetImageMemoryRequirements(device, output, &req);
  VkMemoryFdPropertiesKHR fd_prop = {
      .sType = VK_STRUCTURE_TYPE_MEMORY_FD_PROPERTIES_KHR};
  STEP(fd_props(device, VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
                output_fd, &fd_prop));
  uint32_t idx =
      memory_index(memory, req.memoryTypeBits & fd_prop.memoryTypeBits, 0);
  if (idx == UINT32_MAX)
    goto done;
  VkMemoryDedicatedAllocateInfo dedicated = {
      .sType = VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO,
      .image = output};
  VkImportMemoryFdInfoKHR imp = {
      .sType = VK_STRUCTURE_TYPE_IMPORT_MEMORY_FD_INFO_KHR,
      .pNext = &dedicated,
      .handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
      .fd = output_fd};
  VkMemoryAllocateInfo alloc = {.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                                .pNext = &imp,
                                .allocationSize = req.size,
                                .memoryTypeIndex = idx};
  STEP(vkAllocateMemory(device, &alloc, NULL, &output_memory));
  output_fd = -1;
  STEP(vkBindImageMemory(device, output, output_memory, 0));
  VkImageViewCreateInfo view = {
      .sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
      .image = output,
      .viewType = VK_IMAGE_VIEW_TYPE_2D,
      .format = VK_FORMAT_R8G8B8A8_UNORM,
      .subresourceRange = {.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT,
                           .levelCount = 1,
                           .layerCount = 1}};
  STEP(vkCreateImageView(device, &view, NULL, &output_view));

  // Only qualification uses a CPU-written fixture. The imported client
  // image in production is already filled by its producer.
  VkBufferCreateInfo bci = {.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
                            .size = 64 * 64 + 32 * 32 * 2,
                            .usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
                            .sharingMode = VK_SHARING_MODE_EXCLUSIVE};
  STEP(vkCreateBuffer(device, &bci, NULL, &upload));
  vkGetBufferMemoryRequirements(device, upload, &req);
  idx = memory_index(memory, req.memoryTypeBits,
                     VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
                         VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
  if (idx == UINT32_MAX)
    goto done;
  alloc.pNext = NULL;
  alloc.allocationSize = req.size;
  alloc.memoryTypeIndex = idx;
  STEP(vkAllocateMemory(device, &alloc, NULL, &upload_memory));
  STEP(vkBindBufferMemory(device, upload, upload_memory, 0));
  void *mapped;
  STEP(vkMapMemory(device, upload_memory, 0, VK_WHOLE_SIZE, 0, &mapped));
  memset(mapped, matrix < 0 ? 16 : 81, 64 * 64);
  unsigned char *chroma = (unsigned char *)mapped + 64 * 64;
  for (unsigned i = 0; i < 32 * 32; i++) {
    chroma[2 * i] = matrix < 0 ? 128 : 90;
    chroma[2 * i + 1] = matrix < 0 ? 128 : 240;
  }
  vkUnmapMemory(device, upload_memory);
  VkShaderModuleCreateInfo sci = {
      .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
      .codeSize = (size_t)bytes,
      .pCode = code};
  STEP(vkCreateShaderModule(device, &sci, NULL, &shader));
  VkSamplerCreateInfo si = {
      .sType = VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
      .magFilter = VK_FILTER_NEAREST,
      .minFilter = VK_FILTER_NEAREST,
      .addressModeU = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
      .addressModeV = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
      .addressModeW = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE};
  STEP(vkCreateSampler(device, &si, NULL, &sampler));
  VkDescriptorSetLayoutBinding bindings[3] = {
      {.binding = 0,
       .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
       .descriptorCount = 1,
       .stageFlags = VK_SHADER_STAGE_COMPUTE_BIT},
      {.binding = 1,
       .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
       .descriptorCount = 1,
       .stageFlags = VK_SHADER_STAGE_COMPUTE_BIT},
      {.binding = 2,
       .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
       .descriptorCount = 1,
       .stageFlags = VK_SHADER_STAGE_COMPUTE_BIT}};
  VkDescriptorSetLayoutCreateInfo dl = {
      .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
      .bindingCount = 3,
      .pBindings = bindings};
  STEP(vkCreateDescriptorSetLayout(device, &dl, NULL, &layout));
  VkPushConstantRange range = {.stageFlags = VK_SHADER_STAGE_COMPUTE_BIT,
                               .size = 9 * sizeof(float)};
  VkPipelineLayoutCreateInfo pl = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
      .setLayoutCount = 1,
      .pSetLayouts = &layout,
      .pushConstantRangeCount = 1,
      .pPushConstantRanges = &range};
  STEP(vkCreatePipelineLayout(device, &pl, NULL, &pipeline_layout));
  VkComputePipelineCreateInfo pc = {
      .sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
      .stage = {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                .stage = VK_SHADER_STAGE_COMPUTE_BIT,
                .module = shader,
                .pName = "main"},
      .layout = pipeline_layout};
  STEP(vkCreateComputePipelines(device, VK_NULL_HANDLE, 1, &pc, NULL,
                                &pipeline));
  VkDescriptorPoolSize sizes[2] = {
      {VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 2},
      {VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1}};
  VkDescriptorPoolCreateInfo dpi = {
      .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
      .maxSets = 1,
      .poolSizeCount = 2,
      .pPoolSizes = sizes};
  STEP(vkCreateDescriptorPool(device, &dpi, NULL, &pool));
  VkDescriptorSetAllocateInfo dsa = {
      .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
      .descriptorPool = pool,
      .descriptorSetCount = 1,
      .pSetLayouts = &layout};
  VkDescriptorSet set;
  STEP(vkAllocateDescriptorSets(device, &dsa, &set));
  VkDescriptorImageInfo infos[3] = {
      {sampler, planes[0], VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL},
      {sampler, planes[1], VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL},
      {VK_NULL_HANDLE, output_view, VK_IMAGE_LAYOUT_GENERAL}};
  VkWriteDescriptorSet writes[3] = {0};
  for (unsigned i = 0; i < 3; i++)
    writes[i] =
        (VkWriteDescriptorSet){.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                               .dstSet = set,
                               .dstBinding = i,
                               .descriptorCount = 1,
                               .descriptorType = bindings[i].descriptorType,
                               .pImageInfo = &infos[i]};
  vkUpdateDescriptorSets(device, 3, writes, 0, NULL);
  VkCommandPoolCreateInfo cp = {.sType =
                                    VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
                                .queueFamilyIndex = family};
  STEP(vkCreateCommandPool(device, &cp, NULL, &commands));
  VkCommandBufferAllocateInfo cba = {
      .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
      .commandPool = commands,
      .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
      .commandBufferCount = 1};
  VkCommandBuffer cmd;
  STEP(vkAllocateCommandBuffers(device, &cba, &cmd));
  VkCommandBufferBeginInfo begin = {
      .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
      .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT};
  STEP(vkBeginCommandBuffer(cmd, &begin));
  VkImageMemoryBarrier barrier = {
      .sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
      .oldLayout = VK_IMAGE_LAYOUT_UNDEFINED,
      .newLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
      .dstAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
      .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
      .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
      .image = source,
      .subresourceRange = {.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT,
                           .levelCount = 1,
                           .layerCount = 1}};
  vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,
                       VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL, 0, NULL, 1,
                       &barrier);
  VkBufferImageCopy copies[2] = {
      {.imageSubresource = {VK_IMAGE_ASPECT_PLANE_0_BIT, 0, 0, 1},
       .imageExtent = {64, 64, 1}},
      {.bufferOffset = 64 * 64,
       .imageSubresource = {VK_IMAGE_ASPECT_PLANE_1_BIT, 0, 0, 1},
       .imageExtent = {32, 32, 1}}};
  vkCmdCopyBufferToImage(cmd, upload, source,
                         VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 2, copies);
  barrier.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
  barrier.newLayout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;
  barrier.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
  barrier.dstAccessMask = VK_ACCESS_SHADER_READ_BIT;
  vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT,
                       VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, 0, 0, NULL, 0,
                       NULL, 1, &barrier);
  barrier.image = output;
  barrier.oldLayout = VK_IMAGE_LAYOUT_UNDEFINED;
  barrier.newLayout = VK_IMAGE_LAYOUT_GENERAL;
  barrier.srcAccessMask = 0;
  barrier.dstAccessMask = VK_ACCESS_SHADER_WRITE_BIT;
  vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,
                       VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, 0, 0, NULL, 0,
                       NULL, 1, &barrier);
  vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
  vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline_layout,
                          0, 1, &set, 0, NULL);
  const float kr[] = {.299f, .2126f, .2627f};
  const float kb[] = {.114f, .0722f, .0593f};
  unsigned model = matrix < 0 ? 1 : (unsigned)matrix;
  float params[9] = {255,
                     full ? 0 : 16,
                     full ? 1.0f / 255 : 1.0f / 219,
                     128,
                     full ? 1.0f / 255 : 1.0f / 224,
                     kr[model],
                     kb[model],
                     .5f,
                     .5f};
  vkCmdPushConstants(cmd, pipeline_layout, VK_SHADER_STAGE_COMPUTE_BIT, 0,
                     sizeof(params), params);
  vkCmdDispatch(cmd, 8, 8, 1);
  // External ownership of the shared output is released before EGL uses it.
  barrier.oldLayout = VK_IMAGE_LAYOUT_GENERAL;
  barrier.newLayout = VK_IMAGE_LAYOUT_GENERAL;
  barrier.srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT;
  barrier.dstAccessMask = 0;
  barrier.srcQueueFamilyIndex = family;
  barrier.dstQueueFamilyIndex = VK_QUEUE_FAMILY_EXTERNAL;
  vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
                       VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, 0, 0, NULL, 0,
                       NULL, 1, &barrier);
  STEP(vkEndCommandBuffer(cmd));
  VkQueue queue;
  vkGetDeviceQueue(device, family, 0, &queue);
  VkSubmitInfo submit = {.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
                         .commandBufferCount = 1,
                         .pCommandBuffers = &cmd};
  STEP(vkQueueSubmit(queue, 1, &submit, VK_NULL_HANDLE));
  STEP(vkQueueWaitIdle(queue));
  const unsigned reference[][3] = {{254, 0, 0}, {255, 24, 0}, {255, 10, 0}};
  unsigned neutral[3] = {full ? 16 : 0, full ? 16 : 0, full ? 16 : 0};
  ok = egl_check_output(gbm, bo, matrix < 0 ? neutral : reference[matrix]);
done:
  vkDeviceWaitIdle(device);
  if (commands)
    vkDestroyCommandPool(device, commands, NULL);
  if (pipeline)
    vkDestroyPipeline(device, pipeline, NULL);
  if (pipeline_layout)
    vkDestroyPipelineLayout(device, pipeline_layout, NULL);
  if (pool)
    vkDestroyDescriptorPool(device, pool, NULL);
  if (layout)
    vkDestroyDescriptorSetLayout(device, layout, NULL);
  if (sampler)
    vkDestroySampler(device, sampler, NULL);
  if (shader)
    vkDestroyShaderModule(device, shader, NULL);
  if (output_view)
    vkDestroyImageView(device, output_view, NULL);
  if (output)
    vkDestroyImage(device, output, NULL);
  if (output_memory)
    vkFreeMemory(device, output_memory, NULL);
  if (upload)
    vkDestroyBuffer(device, upload, NULL);
  if (upload_memory)
    vkFreeMemory(device, upload_memory, NULL);
  if (output_fd >= 0)
    close(output_fd);
  if (bo)
    gbm_bo_destroy(bo);
  free(code);
  return ok;
}
#undef STEP

// This test imports a real GBM NV12 allocation. It is intentionally limited
// to a single memory object: disjoint imports require one binding per memory
// plane and must not silently reuse the first plane's FD.
static unsigned passed = 0, failed = 0;
static void probe_gbm_import(VkPhysicalDevice gpu, const char *spv_path) {
  VkPhysicalDeviceDrmPropertiesEXT drm = {
      .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRM_PROPERTIES_EXT};
  VkPhysicalDeviceProperties2 properties = {
      .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &drm};
  vkGetPhysicalDeviceProperties2(gpu, &properties);
  if (!drm.hasRender) {
    puts("No matching DRM render node");
    return;
  }
  char node[128];
  snprintf(node, sizeof(node), "/dev/dri/renderD%lld",
           (long long)drm.renderMinor);
  int fd = open(node, O_RDWR | O_CLOEXEC);
  if (fd < 0) {
    perror(node);
    return;
  }
  struct gbm_device *gbm = gbm_create_device(fd);
  if (!gbm) {
    close(fd);
    return;
  }

  uint32_t qcount = 0;
  vkGetPhysicalDeviceQueueFamilyProperties(gpu, &qcount, NULL);
  VkQueueFamilyProperties *qprops = calloc(qcount, sizeof(*qprops));
  if (!qprops) {
    gbm_device_destroy(gbm);
    close(fd);
    return;
  }
  vkGetPhysicalDeviceQueueFamilyProperties(gpu, &qcount, qprops);
  uint32_t family = 0;
  while (family < qcount && !(qprops[family].queueFlags & VK_QUEUE_COMPUTE_BIT))
    family++;
  free(qprops);
  if (family == qcount) {
    gbm_device_destroy(gbm);
    close(fd);
    return;
  }
  float priority = 1.0f;
  VkDeviceQueueCreateInfo queue = {
      .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
      .queueFamilyIndex = family,
      .queueCount = 1,
      .pQueuePriorities = &priority};
  const char *ext[] = {VK_EXT_IMAGE_DRM_FORMAT_MODIFIER_EXTENSION_NAME,
                       VK_EXT_EXTERNAL_MEMORY_DMA_BUF_EXTENSION_NAME,
                       VK_KHR_EXTERNAL_MEMORY_FD_EXTENSION_NAME};
  VkDeviceCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
                           .queueCreateInfoCount = 1,
                           .pQueueCreateInfos = &queue,
                           .enabledExtensionCount = 3,
                           .ppEnabledExtensionNames = ext};
  VkDevice device = VK_NULL_HANDLE;
  VkResult r = vkCreateDevice(gpu, &ci, NULL, &device);
  if (r != VK_SUCCESS) {
    printf("vkCreateDevice=%d\n", r);
    gbm_device_destroy(gbm);
    close(fd);
    return;
  }
  PFN_vkGetMemoryFdPropertiesKHR fd_props =
      (PFN_vkGetMemoryFdPropertiesKHR)vkGetDeviceProcAddr(
          device, "vkGetMemoryFdPropertiesKHR");
  VkPhysicalDeviceMemoryProperties memory;
  vkGetPhysicalDeviceMemoryProperties(gpu, &memory);
  uint32_t formats[] = {DRM_FORMAT_NV12, DRM_FORMAT_P010};
  VkFormat vk_formats[] = {VK_FORMAT_G8_B8R8_2PLANE_420_UNORM,
                           VK_FORMAT_G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16};
  VkFormat views[][2] = {
      {VK_FORMAT_R8_UNORM, VK_FORMAT_R8G8_UNORM},
      {VK_FORMAT_R10X6_UNORM_PACK16, VK_FORMAT_R10X6G10X6_UNORM_2PACK16}};
  for (unsigned f = 0; f < 2; f++) {
    uint64_t mods[] = {0, UINT64_C(0x0300000000606011)};
    for (unsigned m = 0; m < 2; m++) {
      struct gbm_bo *bo = gbm_bo_create_with_modifiers2(gbm, 64, 64, formats[f],
                                                        &mods[m], 1, 0);
      if (!bo) {
        printf("GBM %.4s modifier=%016llx allocation unavailable\n",
               (char *)&formats[f], (unsigned long long)mods[m]);
        continue;
      }
      VkImage image = VK_NULL_HANDLE;
      VkDeviceMemory allocation = VK_NULL_HANDLE;
      VkImageView plane_views[2] = {VK_NULL_HANDLE, VK_NULL_HANDLE};
      int plane_fd[2] = {-1, -1};
      if (gbm_bo_get_plane_count(bo) != 2)
        goto cleanup;
      VkSubresourceLayout layouts[2] = {{0}};
      for (unsigned i = 0; i < 2; i++) {
        plane_fd[i] = gbm_bo_get_fd_for_plane(bo, i);
        layouts[i].offset = gbm_bo_get_offset(bo, i);
        layouts[i].rowPitch = gbm_bo_get_stride_for_plane(bo, i);
      }
      struct stat a, b;
      if (plane_fd[0] < 0 || plane_fd[1] < 0 || fstat(plane_fd[0], &a) ||
          fstat(plane_fd[1], &b) || a.st_dev != b.st_dev ||
          a.st_ino != b.st_ino) {
        puts("GBM disjoint allocation: skipped by single-object probe");
        goto cleanup;
      }
      VkImageDrmFormatModifierExplicitCreateInfoEXT mod = {
          .sType =
              VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_EXPLICIT_CREATE_INFO_EXT,
          .drmFormatModifier = gbm_bo_get_modifier(bo),
          .drmFormatModifierPlaneCount = 2,
          .pPlaneLayouts = layouts};
      VkExternalMemoryImageCreateInfo external = {
          .sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
          .pNext = &mod,
          .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
      VkImageCreateInfo ici = {
          .sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
          .pNext = &external,
          .flags = VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT,
          .imageType = VK_IMAGE_TYPE_2D,
          .format = vk_formats[f],
          .extent = {64, 64, 1},
          .mipLevels = 1,
          .arrayLayers = 1,
          .samples = VK_SAMPLE_COUNT_1_BIT,
          .tiling = VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT,
          .usage = VK_IMAGE_USAGE_SAMPLED_BIT |
                   (spv_path && f == 0 ? VK_IMAGE_USAGE_TRANSFER_DST_BIT : 0),
          .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
          .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED};
      r = vkCreateImage(device, &ici, NULL, &image);
      printf("GBM %.4s modifier=%016llx image=%d offsets=%llu,%llu "
             "pitches=%llu,%llu\n",
             (char *)&formats[f], (unsigned long long)mod.drmFormatModifier, r,
             (unsigned long long)layouts[0].offset,
             (unsigned long long)layouts[1].offset,
             (unsigned long long)layouts[0].rowPitch,
             (unsigned long long)layouts[1].rowPitch);
      if (r != VK_SUCCESS)
        goto cleanup;
      VkMemoryRequirements req;
      vkGetImageMemoryRequirements(device, image, &req);
      VkMemoryFdPropertiesKHR fdp = {
          .sType = VK_STRUCTURE_TYPE_MEMORY_FD_PROPERTIES_KHR};
      r = fd_props(device, VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
                   plane_fd[0], &fdp);
      if (r != VK_SUCCESS) {
        printf("  fd properties=%d\n", r);
        goto cleanup;
      }
      uint32_t compatible = req.memoryTypeBits & fdp.memoryTypeBits;
      uint32_t type = 0;
      while (type < memory.memoryTypeCount && !(compatible & (1u << type)))
        type++;
      if (type == memory.memoryTypeCount) {
        puts("  no compatible memory type");
        goto cleanup;
      }
      VkMemoryDedicatedAllocateInfo dedicated = {
          .sType = VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO,
          .image = image};
      VkImportMemoryFdInfoKHR import = {
          .sType = VK_STRUCTURE_TYPE_IMPORT_MEMORY_FD_INFO_KHR,
          .pNext = &dedicated,
          .handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
          .fd = plane_fd[0]};
      VkMemoryAllocateInfo alloc = {.sType =
                                        VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                                    .pNext = &import,
                                    .allocationSize = req.size,
                                    .memoryTypeIndex = type};
      r = vkAllocateMemory(device, &alloc, NULL, &allocation);
      printf("  import memory=%d size=%llu\n", r, (unsigned long long)req.size);
      if (r != VK_SUCCESS)
        goto cleanup;
      plane_fd[0] = -1; // transferred to Vulkan only on success
      r = vkBindImageMemory(device, image, allocation, 0);
      printf("  bind=%d\n", r);
      if (r != VK_SUCCESS)
        goto cleanup;
      for (unsigned i = 0; i < 2; i++) {
        VkImageViewCreateInfo view = {
            .sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
            .image = image,
            .viewType = VK_IMAGE_VIEW_TYPE_2D,
            .format = views[f][i],
            .subresourceRange = {.aspectMask = i ? VK_IMAGE_ASPECT_PLANE_1_BIT
                                                 : VK_IMAGE_ASPECT_PLANE_0_BIT,
                                 .levelCount = 1,
                                 .layerCount = 1}};
        r = vkCreateImageView(device, &view, NULL, &plane_views[i]);
        printf("  plane %u raw view=%d\n", i, r);
      }
      if (spv_path && f == 0 && plane_views[0] && plane_views[1]) {
        puts("  compute limited range:");
        if (compute_roundtrip(device, &memory, family, fd_props, gbm, image,
                              plane_views, 0, -1, spv_path))
          passed++;
        else
          failed++;
        puts("  compute full range:");
        if (compute_roundtrip(device, &memory, family, fd_props, gbm, image,
                              plane_views, 1, -1, spv_path))
          passed++;
        else
          failed++;
        for (int matrix = 0; matrix < 3; matrix++) {
          printf("  compute matrix %d:", matrix);
          puts("");
          if (compute_roundtrip(device, &memory, family, fd_props, gbm, image,
                                plane_views, 0, matrix, spv_path))
            passed++;
          else
            failed++;
        }
      }
    cleanup:
      for (unsigned i = 0; i < 2; i++) {
        if (plane_views[i])
          vkDestroyImageView(device, plane_views[i], NULL);
        if (plane_fd[i] >= 0)
          close(plane_fd[i]);
      }
      if (image)
        vkDestroyImage(device, image, NULL);
      if (allocation)
        vkFreeMemory(device, allocation, NULL);
      gbm_bo_destroy(bo);
    }
  }
  vkDestroyDevice(device, NULL);
  gbm_device_destroy(gbm);
  close(fd);
}

int main(int argc, char **argv) {
  VkApplicationInfo app = {.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
                           .apiVersion = VK_API_VERSION_1_2};
  VkInstanceCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                             .pApplicationInfo = &app};
  VkInstance instance;
  if (vkCreateInstance(&ci, NULL, &instance) != VK_SUCCESS)
    return 1;
  uint32_t n = 0;
  if (vkEnumeratePhysicalDevices(instance, &n, NULL) != VK_SUCCESS || !n)
    return 2;
  VkPhysicalDevice *gpus = calloc(n, sizeof(*gpus));
  if (!gpus)
    return 2;
  vkEnumeratePhysicalDevices(instance, &n, gpus);
  for (uint32_t i = 0; i < n; i++) {
    VkPhysicalDeviceProperties p;
    vkGetPhysicalDeviceProperties(gpus[i], &p);
    if (p.deviceType == VK_PHYSICAL_DEVICE_TYPE_CPU)
      continue;
    printf("GPU: %s vendor=%04x\n", p.deviceName, p.vendorID);
    uint32_t count = 0;
    vkEnumerateDeviceExtensionProperties(gpus[i], NULL, &count, NULL);
    VkExtensionProperties *ext = calloc(count, sizeof(*ext));
    if (!ext)
      continue;
    vkEnumerateDeviceExtensionProperties(gpus[i], NULL, &count, ext);
    const char *required[] = {
        "VK_EXT_image_drm_format_modifier", "VK_EXT_external_memory_dma_buf",
        "VK_KHR_external_memory_fd", "VK_KHR_external_semaphore_fd",
        "VK_EXT_physical_device_drm"};
    int import_possible = 1;
    for (unsigned j = 0; j < sizeof(required) / sizeof(required[0]); j++) {
      int yes = has_extension(ext, count, required[j]);
      printf("  %s=%d\n", required[j], yes);
      if ((j < 3 || j == 4) && !yes)
        import_possible = 0;
    }
    free(ext);
    VkPhysicalDeviceSamplerYcbcrConversionFeatures yuv = {
        .sType =
            VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SAMPLER_YCBCR_CONVERSION_FEATURES};
    VkPhysicalDeviceFeatures2 features = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, .pNext = &yuv};
    vkGetPhysicalDeviceFeatures2(gpus[i], &features);
    printf("  samplerYcbcrConversion=%u\n", yuv.samplerYcbcrConversion);
    if (!import_possible)
      continue;
    probe_format(gpus[i], "NV12 sampled", VK_FORMAT_G8_B8R8_2PLANE_420_UNORM,
                 VK_IMAGE_USAGE_SAMPLED_BIT, 0);
    probe_format(gpus[i], "NV12 mutable", VK_FORMAT_G8_B8R8_2PLANE_420_UNORM,
                 VK_IMAGE_USAGE_SAMPLED_BIT,
                 VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT);
    probe_format(gpus[i], "P010 sampled",
                 VK_FORMAT_G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16,
                 VK_IMAGE_USAGE_SAMPLED_BIT, 0);
    probe_format(gpus[i], "P010 mutable",
                 VK_FORMAT_G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16,
                 VK_IMAGE_USAGE_SAMPLED_BIT,
                 VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT);
    probe_format(gpus[i], "R8 sampled", VK_FORMAT_R8_UNORM,
                 VK_IMAGE_USAGE_SAMPLED_BIT, 0);
    probe_format(gpus[i], "RG8 sampled", VK_FORMAT_R8G8_UNORM,
                 VK_IMAGE_USAGE_SAMPLED_BIT, 0);
    probe_format(gpus[i], "R16 sampled", VK_FORMAT_R16_UNORM,
                 VK_IMAGE_USAGE_SAMPLED_BIT, 0);
    probe_format(gpus[i], "RG16 sampled", VK_FORMAT_R16G16_UNORM,
                 VK_IMAGE_USAGE_SAMPLED_BIT, 0);
    probe_format(gpus[i], "RGBA8 output", VK_FORMAT_R8G8B8A8_UNORM,
                 VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT |
                     VK_IMAGE_USAGE_STORAGE_BIT | VK_IMAGE_USAGE_SAMPLED_BIT,
                 0);
    if (p.vendorID == 0x10de)
      probe_gbm_import(gpus[i], argc > 1 ? argv[1] : NULL);
  }
  free(gpus);
  vkDestroyInstance(instance, NULL);
  if (argc > 1) {
    printf("GPU roundtrips: %u passed, %u failed", passed, failed);
    puts("");
    return failed || !passed ? 1 : 0;
  }
  return 0;
}
