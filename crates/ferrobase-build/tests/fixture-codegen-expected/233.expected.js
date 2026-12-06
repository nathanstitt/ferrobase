import type { ViewProps } from '../../../../../Libraries/Components/View/ViewPropTypes';
import type { ColorValue } from '../../../../../Libraries/StyleSheet/StyleSheet';
import type { WithDefault } from '../../../../../Libraries/Types/CodegenTypes';
import type { HostComponent } from '../../../types/HostComponent';
import codegenNativeComponent from '../../../../../Libraries/Utilities/codegenNativeComponent';
type RCTActivityIndicatorViewNativeProps = Readonly<{
  ...ViewProps,
  hidesWhenStopped?: WithDefault<boolean, true>,
  animating?: WithDefault<boolean, true>,
  color?: ?ColorValue,
  size?: WithDefault<'small' | 'large', 'small'>,
}>;
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'ActivityIndicatorView';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "ActivityIndicatorView",
  validAttributes: {
    hidesWhenStopped: true,
    animating: true,
    color: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    size: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
