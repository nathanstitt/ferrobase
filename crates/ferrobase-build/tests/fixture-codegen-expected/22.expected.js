import type { ViewProps } from 'react-native';
import type { DirectEventHandler, WithDefault } from 'react-native/Libraries/Types/CodegenTypes';
import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';
interface NativeProps extends ViewProps {
  title: string;
  systemImage?: string;
  disabled?: boolean;
  bordered?: WithDefault<boolean, true>;
  prominent?: boolean;
  onButtonPress?: DirectEventHandler<Readonly<{}>>;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'OneMacButton';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "OneMacButton",
  directEventTypes: {
    topButtonPress: {
      registrationName: "onButtonPress"
    }
  },
  validAttributes: {
    title: true,
    systemImage: true,
    disabled: true,
    bordered: true,
    prominent: true,
    ...ConditionallyIgnoredEventHandlers({
      onButtonPress: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
