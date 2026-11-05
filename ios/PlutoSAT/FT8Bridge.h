#include <stddef.h>
#include <stdint.h>
void *ft8_decoder_new(uint32_t mode);
void ft8_decoder_free(void *handle);
void ft8_configure(void *handle, float min, float max, int32_t passes, int32_t candidates, int32_t osd);
void ft8_add_call(void *handle, const uint8_t *call, size_t len);
const char *ft8_decode(void *handle, const float *samples, size_t count, float rate, double slot);

const float *ft8_encode(void *handle, const uint8_t *text, size_t len, float frequency, size_t *count);
