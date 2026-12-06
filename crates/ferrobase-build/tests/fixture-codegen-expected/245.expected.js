import type { ViewProps } from '../../../../../Libraries/Components/View/ViewPropTypes';
import type { WithDefault } from '../../../../../Libraries/Types/CodegenTypes';
import type { HostComponent } from '../../../types/HostComponent';
import codegenNativeComponent from '../../../../../Libraries/Utilities/codegenNativeComponent';
type UnimplementedNativeViewNativeProps = Readonly<{
  ...ViewProps,
  name?: WithDefault<string, ''>,
}>;
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'UnimplementedNativeView';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "UnimplementedNativeView",
  validAttributes: {
    name: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
